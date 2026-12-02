//! Wi-Fi for the frontend's network screen, through wpa_supplicant's control
//! socket (a datagram socket in /run/wpa_supplicant, plain-text commands):
//!
//!   sold wifi scan                prints `network SIGNAL SECURITY SSID` lines,
//!                                 the strongest first (SECURITY: open, wpa),
//!                                 then `saved SSID` for the network kept
//!   sold wifi join SSID [PASS]    prints `joining`, then `connected ADDRESS`
//!                                 or `failed REASON` (wrong-password,
//!                                 not-found, no-address, ...); with no
//!                                 password, the network kept is chosen
//!                                 again with its own
//!   sold wifi forget              forgets the network, the radio goes off
//!   sold wifi status              prints `off`, `searching` or
//!                                 `connected SSID ADDRESS`
//!
//! A join told to stop (SIGTERM, SIGINT or SIGHUP: the frontend gives it up) puts things back as a
//! failed one does, then ends with an error: the network it added is removed, the one kept is
//! chosen again and the file is saved. That takes well under a second.
//!
//! The network is kept in /data/wifi/wpa_supplicant.conf, which S41wifi
//! reads at boot: with it the console joins the network by itself, without
//! it the radio stays off. Scanning or joining with no file yet writes an
//! empty one and starts Wi-Fi.

use std::error::Error;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crate::data;

type Res<T> = Result<T, Box<dyn Error>>;

const SOCKET: &str = "/run/wpa_supplicant/wlan0";
/// How long a command waits for its answer.
const REPLY_WAIT: Duration = Duration::from_secs(5);
/// The same once a stop is asked for: the cleanup does not wait long on a wpa_supplicant that does
/// not answer.
const STOP_REPLY_WAIT: Duration = Duration::from_secs(1);
/// How often a wait for events looks at whether a stop was asked for (a signal that arrives just
/// before the wait starts to block does not interrupt it).
const STOP_CHECK: Duration = Duration::from_millis(200);
const STOPPED: &str = "stopped by a signal";

/// Set by SIGTERM, SIGINT and SIGHUP once `stop_on_signals` has been called.
static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop_requested(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

/// Makes the signals that end the command set `STOP`, which the waits of a join look at, instead
/// of ending the process in the middle of what it changed. No SA_RESTART: a wait on the socket is
/// cut short by the signal either way.
fn stop_on_signals() {
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only stores into an atomic; the sigaction is zeroed, then filled in.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = stop_requested as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}
/// The country whose radio rules apply (channels and power): Poland.
const COUNTRY: &str = "PL";

fn conf() -> PathBuf {
    data::root().join("wifi/wpa_supplicant.conf")
}

/// A connection to wpa_supplicant's control socket.
struct Ctrl {
    sock: UnixDatagram,
    path: PathBuf,
    /// Whether the command was told to stop (STOP; a test has its own).
    stop: &'static AtomicBool,
}

impl Ctrl {
    fn open() -> Res<Ctrl> {
        // One socket of its own each: sold web asks from several threads.
        static OPENED: AtomicU32 = AtomicU32::new(0);
        let n = OPENED.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("sold-wpa-{}-{n}", std::process::id()));
        Ctrl::connect(path, SOCKET)
    }

    /// A socket bound at `path`, connected to wpa_supplicant's at `server`.
    fn connect(path: PathBuf, server: impl AsRef<Path>) -> Res<Ctrl> {
        let _ = std::fs::remove_file(&path);
        let sock = UnixDatagram::bind(&path)?;
        // From here the file goes when the connection does, a connect that fails included.
        let ctrl = Ctrl { sock, path, stop: &STOP };
        ctrl.sock.connect(server)?;
        ctrl.sock.set_read_timeout(Some(REPLY_WAIT))?;
        Ok(ctrl)
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// How long a command waits for its answer: not long once a stop is asked for.
    fn reply_wait(&self) -> Duration {
        if self.stopped() { STOP_REPLY_WAIT } else { REPLY_WAIT }
    }

    /// Sends a command and returns its answer; events that come in between
    /// (lines starting with `<`) are skipped.
    fn ask(&self, cmd: &str) -> Res<String> {
        self.sock.set_read_timeout(Some(self.reply_wait()))?;
        self.sock.send(cmd.as_bytes())?;
        let mut buf = vec![0; 16384];
        loop {
            let n = match self.sock.recv(&mut buf) {
                Ok(n) => n,
                // A signal cut the wait short (a socket with a timeout is never restarted): the
                // answer is still awaited, if a stop was asked for not for long.
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    self.sock.set_read_timeout(Some(self.reply_wait()))?;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let reply = String::from_utf8_lossy(&buf[..n]).into_owned();
            if !reply.starts_with('<') {
                return Ok(reply);
            }
        }
    }

    fn ok(&self, cmd: &str) -> Res<()> {
        let reply = self.ask(cmd)?;
        if reply.trim() == "OK" { Ok(()) } else { Err(format!("{}: {}", cmd.split(' ').next().unwrap_or(cmd), reply.trim()).into()) }
    }

    /// The next event, as `CTRL-EVENT-...` without its `<N>` level, or None
    /// when `until` has passed or a stop was asked for.
    fn event(&self, until: Instant) -> Option<String> {
        let mut buf = vec![0; 4096];
        let mut found = None;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            if self.stopped() {
                break;
            }
            let _ = self.sock.set_read_timeout(Some(left.min(STOP_CHECK).max(Duration::from_millis(1))));
            if let Ok(n) = self.sock.recv(&mut buf) {
                let msg = String::from_utf8_lossy(&buf[..n]).into_owned();
                if let Some(rest) = msg.strip_prefix('<') {
                    found = Some(rest.split_once('>').map(|(_, e)| e.to_owned()).unwrap_or_default());
                    break;
                }
            }
        }
        // The wait shortened the timeout down to what was left of it; the commands that follow
        // (DETACH, SAVE_CONFIG) get the normal one, or a late answer would be read as the next's.
        let _ = self.sock.set_read_timeout(Some(self.reply_wait()));
        found
    }

    fn status(&self) -> Res<Vec<(String, String)>> {
        Ok(self.ask("STATUS")?.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect())
    }
}

impl Drop for Ctrl {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// wpa_supplicant running with the console's file, starting Wi-Fi if needed.
fn up() -> Res<Ctrl> {
    let conf = conf();
    if !conf.exists() {
        std::fs::create_dir_all(conf.parent().unwrap())?;
        data::replace(&conf, format!("ctrl_interface=/run/wpa_supplicant\nupdate_config=1\ncountry={COUNTRY}\n").as_bytes())?;
    }
    if let Ok(ctrl) = Ctrl::open() {
        return Ok(ctrl);
    }
    Command::new("/etc/init.d/S41wifi").arg("up").status()?;
    // S41wifi starts it in the background: the driver and its firmware take a
    // few seconds.
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        match Ctrl::open() {
            Ok(ctrl) => return Ok(ctrl),
            Err(_) if STOP.load(Ordering::Relaxed) => return Err(STOPPED.into()),
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(250)),
            Err(e) => return Err(format!("Wi-Fi did not start: {e}").into()),
        }
    }
}

/// An SSID as wpa_supplicant prints it in scan results, with \xNN escapes,
/// back to its bytes and then to text.
fn unescape(s: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b == b'\\' {
            match bytes.next() {
                Some(b'x') => {
                    let hex: Vec<u8> = bytes.by_ref().take(2).collect();
                    if let Some(v) = std::str::from_utf8(&hex).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                        out.push(v);
                    }
                }
                Some(c) => out.push(c),
                None => {}
            }
        } else {
            out.push(b);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

pub fn scan() -> Res<()> {
    let ctrl = up()?;
    ctrl.ok("ATTACH")?;
    // A scan already running answers FAIL-BUSY; its results come all the same.
    let _ = ctrl.ask("SCAN");
    let until = Instant::now() + Duration::from_secs(10);
    while let Some(event) = ctrl.event(until) {
        if event.starts_with("CTRL-EVENT-SCAN-RESULTS") {
            break;
        }
    }
    let _ = ctrl.ask("DETACH");
    for (signal, security, ssid) in access_points(&ctrl)? {
        println!("network {signal} {security} {ssid}");
    }
    // The network kept, which the screen shows as saved and joins again without a password: each
    // name once, as a network may be kept twice (two passwords tried for it).
    let mut names: Vec<String> = Vec::new();
    for (_, ssid) in saved(&ctrl.ask("LIST_NETWORKS")?) {
        if !names.contains(&ssid) {
            println!("saved {ssid}");
            names.push(ssid);
        }
    }
    Ok(())
}

/// What `BSS N` is asked for: the signal level (bit 7 of wpa_supplicant's mask), the flags (11) and
/// the name (12). Whole, an entry carries the access point's information elements in hex, and one
/// that does not fit the control interface's reply comes back empty.
const BSS_FIELDS: &str = "1880";
/// More access points than wpa_supplicant keeps (bss_max_count, 200 unless the file says more).
const MAX_ACCESS_POINTS: usize = 1000;

/// The networks in range, the strongest first, from wpa_supplicant's table of access points read an
/// entry at a time (BSS N, until the reply is empty). SCAN_RESULTS gives the table in one reply of
/// at most 4096 bytes, about forty access points, in the table's order and not the signal's: a
/// network seen on a crowded street could be cut off. One line per network, so a network seen on
/// several access points keeps its strongest.
fn access_points(ctrl: &Ctrl) -> Res<Vec<(i32, &'static str, String)>> {
    let mut nets: Vec<(i32, &'static str, String)> = Vec::new();
    for index in 0..MAX_ACCESS_POINTS {
        let reply = ctrl.ask(&format!("BSS {index} MASK={BSS_FIELDS}"))?;
        if reply.trim().is_empty() || reply.starts_with("FAIL") {
            break;
        }
        let Some((signal, security, ssid)) = bss_entry(&reply) else { continue };
        if ssid.is_empty() || ssid.chars().all(|c| c == '\0') {
            continue;
        }
        match nets.iter_mut().find(|n| n.2 == ssid) {
            Some(n) if n.0 < signal => n.0 = signal,
            Some(_) => {}
            None => nets.push((signal, security, ssid)),
        }
    }
    nets.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(nets)
}

/// An access point from BSS N's reply, a `key=value` line each: its signal level, how it is secured
/// (open, wpa) and its name.
fn bss_entry(reply: &str) -> Option<(i32, &'static str, String)> {
    let (mut signal, mut flags, mut ssid) = (-100, "", None);
    for line in reply.lines() {
        match line.split_once('=') {
            Some(("level", value)) => signal = value.trim().parse().unwrap_or(-100),
            Some(("flags", value)) => flags = value,
            Some(("ssid", value)) => ssid = Some(unescape(value)),
            _ => {}
        }
    }
    let security = if flags.contains("WPA") || flags.contains("SAE") || flags.contains("RSN") { "wpa" } else { "open" };
    Some((signal, security, ssid?))
}

/// The networks kept (LIST_NETWORKS: a header, then id, ssid, bssid and flags a line, tab apart):
/// their ids and names, the one joined now first.
fn saved(list: &str) -> Vec<(String, String)> {
    let mut kept: Vec<(bool, String, String)> = list
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut f = line.split('\t');
            let (id, ssid) = (f.next()?.trim(), unescape(f.next()?));
            let current = f.nth(1).is_some_and(|flags| flags.contains("[CURRENT]"));
            (!id.is_empty() && !ssid.is_empty()).then(|| (!current, id.to_owned(), ssid))
        })
        .collect();
    kept.sort_by_key(|k| k.0);
    kept.into_iter().map(|(_, id, ssid)| (id, ssid)).collect()
}

pub fn join(ssid: &str, pass: Option<&str>) -> Res<()> {
    if let Some(pass) = pass
        && !(8..=63).contains(&pass.len())
    {
        println!("failed bad-password");
        return Ok(());
    }
    stop_on_signals();
    let ctrl = up()?;
    if join_by(&ctrl, ssid, pass)? {
        address(&ctrl)?;
    }
    Ok(())
}

/// Select and authenticate a network. DHCP is separate, so this can be checked with a local
/// control-socket fixture without signalling any real network process.
fn join_by(ctrl: &Ctrl, ssid: &str, pass: Option<&str>) -> Res<bool> {
    if ctrl.stopped() {
        return Err(STOPPED.into());
    }
    println!("joining");
    // The network kept, chosen again with no password: with its own, and kept should it not
    // answer now (out of reach, say), as it is the console's.
    let previous = saved(&ctrl.ask("LIST_NETWORKS")?);
    let kept = if pass.is_none() { previous.iter().find(|(_, s)| s == ssid).cloned() } else { None };
    let fresh = kept.is_none();
    let id = match kept {
        Some((id, _)) => id,
        None => {
            // Keep working credentials until the replacement has actually connected.
            let id = ctrl.ask("ADD_NETWORK")?.trim().to_owned();
            if id.parse::<u32>().is_err() {
                return Err(format!("ADD_NETWORK: {id}").into());
            }
            if let Err(error) = configure(ctrl, &id, ssid, pass) {
                // Half made, it would be there for a later join to select and save in place of the
                // network that works.
                let _ = ctrl.ok(&format!("REMOVE_NETWORK {id}"));
                return Err(error);
            }
            id
        }
    };
    if let Err(error) = ctrl.ok("ATTACH").and_then(|()| ctrl.ok(&format!("SELECT_NETWORK {id}"))) {
        if fresh {
            let _ = ctrl.ok(&format!("REMOVE_NETWORK {id}"));
        }
        return Err(error);
    }
    let until = Instant::now() + Duration::from_secs(30);
    let mut failure = Some("timeout");
    while let Some(event) = ctrl.event(until) {
        let network = event.split_whitespace().find_map(|field| field.trim_matches(['[', ']']).strip_prefix("id="));
        let ours = network == Some(id.as_str());
        if event.starts_with("CTRL-EVENT-CONNECTED") && ours {
            failure = None;
            break;
        }
        if event.starts_with("CTRL-EVENT-SSID-TEMP-DISABLED") && ours && event.contains("WRONG_KEY") {
            failure = Some("wrong-password");
            break;
        }
        // Not seen in a scan yet; it may still turn up before the time is out.
        if event.starts_with("CTRL-EVENT-NETWORK-NOT-FOUND") {
            failure = Some("not-found");
        }
    }
    // Told to stop while it waited: put back as a join that failed is, then the command ends.
    let stopped = failure.is_some() && ctrl.stopped();
    if stopped {
        failure = Some("stopped");
    }
    let _ = ctrl.ask("DETACH");
    if let Some(reason) = failure {
        // A new network that did not work is not kept, or it would be tried at every boot; the
        // one kept stays.
        if fresh {
            let _ = ctrl.ok(&format!("REMOVE_NETWORK {id}"));
            if let Some((before, _)) = previous.first() {
                let _ = ctrl.ok(&format!("SELECT_NETWORK {before}"));
            }
            let _ = ctrl.ok("SAVE_CONFIG");
        }
        if stopped {
            return Err(STOPPED.into());
        }
        println!("failed {reason}");
        return Ok(false);
    }
    if fresh {
        // One working network is kept, once the new one can replace the previous one.
        for (before, _) in &previous {
            ctrl.ok(&format!("REMOVE_NETWORK {before}"))?;
        }
    }
    ctrl.ok("SAVE_CONFIG")?;
    Ok(true)
}

/// A network just added, set up for a name and a password or none.
fn configure(ctrl: &Ctrl, id: &str, ssid: &str, pass: Option<&str>) -> Res<()> {
    ctrl.ok(&format!("SET_NETWORK {id} ssid {}", hex(ssid)))?;
    ctrl.ok(&format!("SET_NETWORK {id} scan_ssid 1"))?;
    match pass {
        Some(pass) => {
            // WPA2 or WPA3, whichever the network offers.
            ctrl.ok(&format!("SET_NETWORK {id} key_mgmt WPA-PSK SAE"))?;
            ctrl.ok(&format!("SET_NETWORK {id} ieee80211w 1"))?;
            ctrl.ok(&format!("SET_NETWORK {id} psk \"{pass}\""))
        }
        None => ctrl.ok(&format!("SET_NETWORK {id} key_mgmt NONE")),
    }
}

fn address(ctrl: &Ctrl) -> Res<()> {
    // The address comes from udhcpc, which S41wifi left running. Started
    // with no network to ask, it waits 20 s between rounds of asking, so it
    // is told to ask again now (SIGUSR1).
    if let Some(pid) = std::fs::read_to_string("/run/udhcpc.wlan0.pid").ok().and_then(|p| p.trim().parse().ok()) {
        // SAFETY: kill only sends a signal.
        unsafe { libc::kill(pid, libc::SIGUSR1) };
    }
    let until = Instant::now() + Duration::from_secs(15);
    while Instant::now() < until {
        if ctrl.stopped() {
            return Err(STOPPED.into());
        }
        if let Some((_, ip)) = ctrl.status()?.into_iter().find(|(k, _)| k == "ip_address") {
            println!("connected {ip}");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    println!("failed no-address");
    Ok(())
}

pub fn forget() -> Res<()> {
    let _ = Command::new("/etc/init.d/S41wifi").arg("stop").status();
    let conf = conf();
    if conf.exists() {
        std::fs::remove_file(&conf)?;
    }
    // The Zero 2 W's kernel has the chip's vendor part as a module of its
    // own, which holds brcmfmac until it goes first; the Pi 5's has none.
    for module in ["brcmfmac_cyw", "brcmfmac"] {
        let _ = Command::new("modprobe").args(["-r", module]).stderr(std::process::Stdio::null()).status();
    }
    println!("off");
    Ok(())
}

pub fn status() -> Res<()> {
    let Ok(ctrl) = Ctrl::open() else {
        println!("off");
        return Ok(());
    };
    match joined_by(&ctrl)? {
        Some((ssid, ip)) => println!("connected {ssid} {ip}"),
        None => println!("searching"),
    }
    Ok(())
}

/// The network joined and the console's address in it, if one is.
pub fn joined() -> Option<(String, String)> {
    joined_by(&Ctrl::open().ok()?).ok().flatten()
}

fn joined_by(ctrl: &Ctrl) -> Res<Option<(String, String)>> {
    let status = ctrl.status()?;
    let get = |key: &str| status.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    Ok(match (get("wpa_state"), get("ssid"), get("ip_address")) {
        (Some("COMPLETED"), Some(ssid), Some(ip)) => Some((unescape(ssid), ip.to_owned())),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// LIST_NETWORKS read for the networks kept: ids and names, escaped ones too, the header and
    /// empty lines skipped.
    #[test]
    fn the_networks_kept_are_read() {
        let list = "network id / ssid / bssid / flags\n0\tCudy-37D0\tany\t[CURRENT]\n1\tDom \\xc5\\x81\\xc3\\xb3d\\xc5\\xba\tany\t\n\n";
        let kept = saved(list);
        assert_eq!(kept, [("0".to_owned(), "Cudy-37D0".to_owned()), ("1".to_owned(), "Dom Łódź".to_owned())]);
        // A network kept twice (two passwords tried): the one joined now first, for join to choose.
        let twice = "network id / ssid / bssid / flags\n0\tCudy\tany\t\n1\tCudy\tany\t[CURRENT]\n";
        assert_eq!(saved(twice), [("1".to_owned(), "Cudy".to_owned()), ("0".to_owned(), "Cudy".to_owned())]);
        assert!(saved("network id / ssid / bssid / flags\n").is_empty());
    }

    #[test]
    fn a_crowded_street_is_read_whole() {
        // 140 access points for 100 names: more than SCAN_RESULTS gives in one reply (4096 bytes),
        // in the table's order. Some are open, hidden or named in UTF-8.
        let level = |i: usize| -30 - ((i * 7) % 60) as i32;
        let table = move |i: usize| -> Option<String> {
            let (name, flags) = match i {
                140 => return None,
                7 => ("".to_owned(), "[ESS]"),
                8 => ("\\x00\\x00\\x00".to_owned(), "[ESS]"),
                9 => ("Dom \\xc5\\x81\\xc3\\xb3d\\xc5\\xba".to_owned(), "[WPA2-PSK-CCMP][ESS]"),
                10 => ("Cafe".to_owned(), "[ESS]"),
                _ => (format!("Net{}", i % 100), "[WPA2-PSK-CCMP][SAE-H2E][ESS]"),
            };
            Some(format!("level={}\nflags={flags}\nssid={name}\n", level(i)))
        };
        let (ctrl, simulated) = peer(&IDLE, move |command| {
            let index = command.strip_prefix("BSS ")?.split(' ').next()?.parse::<usize>().ok()?;
            assert!(command.ends_with(&format!("MASK={BSS_FIELDS}")), "{command}");
            // The end of the table is an empty reply, as wpa_supplicant's is.
            Some(table(index).unwrap_or_default())
        });
        let nets = access_points(&ctrl).unwrap();
        ctrl.sock.send(b"TEST-DONE").unwrap();
        let seen = simulated.join().unwrap();
        assert_eq!(seen.last().map(String::as_str), Some("BSS 140 MASK=1880"));
        assert_eq!(seen.len(), 141);
        // The hundred Net names (Net7 to Net10 only from 107 to 110), Cafe and Dom Łódź; the hidden
        // ones, 7 and 8, are not there.
        let strongest = |name: &str| (0..140).filter(|&i| i != 7 && i != 8 && i != 9 && i != 10 && format!("Net{}", i % 100) == name).map(level).max();
        for (signal, security, ssid) in &nets {
            match ssid.as_str() {
                "Cafe" => assert_eq!((*signal, *security), (level(10), "open")),
                "Dom Łódź" => assert_eq!((*signal, *security), (level(9), "wpa")),
                name => assert_eq!((Some(*signal), *security), (strongest(name), "wpa"), "{name}"),
            }
        }
        let mut names: Vec<&str> = nets.iter().map(|n| n.2.as_str()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), nets.len(), "a network twice");
        assert_eq!(nets.len(), 100 + 2);
        assert!(nets.windows(2).all(|w| w[0].0 >= w[1].0), "not the strongest first");
        assert!(!nets.iter().any(|n| n.2.is_empty() || n.2.contains('\0')), "a hidden network was listed");
    }

    #[test]
    fn an_access_point_is_read_from_its_lines() {
        assert_eq!(bss_entry("level=-61\nflags=[WPA2-PSK-CCMP][ESS]\nssid=Home\n"), Some((-61, "wpa", "Home".to_owned())));
        assert_eq!(bss_entry("level=-40\nflags=[ESS]\nssid=a=b \\x22q\\x22\n"), Some((-40, "open", "a=b \"q\"".to_owned())));
        assert_eq!(bss_entry("level=-70\nflags=[RSN-SAE-CCMP]\nssid=\n"), Some((-70, "wpa", String::new())));
        assert_eq!(bss_entry("level=bad\nflags=\nssid=x\n"), Some((-100, "open", "x".to_owned())));
        assert_eq!(bss_entry("level=-50\nflags=[ESS]\n"), None, "no name line");
    }

    /// The stop flag of a test that is not told to stop.
    static IDLE: AtomicBool = AtomicBool::new(false);

    /// A wpa_supplicant for a test: answers each command as `reply` says (None: not at all) until it
    /// gets TEST-DONE, which the test sends through the connection; the join handle gives the
    /// commands it saw.
    fn peer(stop: &'static AtomicBool, reply: impl Fn(&str) -> Option<String> + Send + 'static) -> (Ctrl, std::thread::JoinHandle<Vec<String>>) {
        let (client, server) = UnixDatagram::pair().unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        server.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let simulated = std::thread::spawn(move || {
            let (mut seen, mut buffer) = (Vec::new(), [0; 1024]);
            while let Ok(n) = server.recv(&mut buffer) {
                let command = String::from_utf8_lossy(&buffer[..n]).into_owned();
                if command == "TEST-DONE" {
                    break;
                }
                if let Some(text) = reply(&command) {
                    server.send(text.as_bytes()).unwrap();
                }
                seen.push(command);
            }
            seen
        });
        (Ctrl { sock: client, path: PathBuf::new(), stop }, simulated)
    }

    #[test]
    fn waiting_for_events_leaves_the_normal_reply_timeout() {
        let (client, server) = UnixDatagram::pair().unwrap();
        let ctrl = Ctrl { sock: client, path: PathBuf::new(), stop: &IDLE };
        assert_eq!(ctrl.event(Instant::now() + Duration::from_millis(30)), None);
        assert_eq!(ctrl.sock.read_timeout().unwrap(), Some(REPLY_WAIT), "a wait ran out");
        server.send(b"<3>CTRL-EVENT-CONNECTED - Connection completed [id=0 id_str=]").unwrap();
        let event = ctrl.event(Instant::now() + Duration::from_secs(2));
        assert_eq!(event.as_deref(), Some("CTRL-EVENT-CONNECTED - Connection completed [id=0 id_str=]"));
        assert_eq!(ctrl.sock.read_timeout().unwrap(), Some(REPLY_WAIT), "an event came");
    }

    #[test]
    fn a_failed_connection_leaves_no_socket_file() {
        let dir = data::scratch("wifi-connect");
        let mine = dir.join("mine");
        assert!(Ctrl::connect(mine.clone(), dir.join("no-wpa-supplicant")).is_err());
        assert!(!mine.exists(), "the socket file stayed");
        let _server = UnixDatagram::bind(dir.join("wpa")).unwrap();
        let ctrl = Ctrl::connect(mine.clone(), dir.join("wpa")).unwrap();
        assert!(mine.exists());
        drop(ctrl);
        assert!(!mine.exists(), "the socket file stayed after the connection");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_network_half_set_up_is_removed() {
        // Each step in turn failing: the network added has to go, or a later join could select
        // and save it in place of the real one.
        for failing in ["SET_NETWORK 1 ssid", "SET_NETWORK 1 scan_ssid", "SET_NETWORK 1 key_mgmt", "SET_NETWORK 1 psk", "ATTACH", "SELECT_NETWORK 1"] {
            let (ctrl, simulated) = peer(&IDLE, move |command| {
                Some(match command {
                    "LIST_NETWORKS" => "network id / ssid / bssid / flags\n".into(),
                    "ADD_NETWORK" => "1\n".into(),
                    _ if command.starts_with(failing) => "FAIL\n".into(),
                    _ => "OK\n".into(),
                })
            });
            assert!(join_by(&ctrl, "Home", Some("password1")).is_err(), "{failing} went unnoticed");
            ctrl.sock.send(b"TEST-DONE").unwrap();
            let seen = simulated.join().unwrap();
            assert_eq!(seen.last().map(String::as_str), Some("REMOVE_NETWORK 1"), "after {failing}: {seen:?}");
            assert!(!seen.iter().any(|c| c == "SAVE_CONFIG"), "after {failing}: {seen:?}");
        }
        // No network was made: there is nothing to remove.
        let (ctrl, simulated) = peer(&IDLE, |command| Some(if command == "LIST_NETWORKS" { "network id / ssid / bssid / flags\n".into() } else { "FAIL\n".into() }));
        assert!(join_by(&ctrl, "Home", Some("password1")).is_err());
        ctrl.sock.send(b"TEST-DONE").unwrap();
        assert_eq!(simulated.join().unwrap(), ["LIST_NETWORKS", "ADD_NETWORK"]);
    }

    #[test]
    fn a_join_told_to_stop_puts_things_back_and_ends_with_an_error() {
        static TOLD: AtomicBool = AtomicBool::new(false);
        let (ctrl, simulated) = peer(&TOLD, |command| {
            Some(match command {
                "LIST_NETWORKS" => "network id / ssid / bssid / flags\n0\tHome\tany\t[CURRENT]\n".into(),
                "ADD_NETWORK" => "1\n".into(),
                // The signal comes while the join waits for a connection that never comes.
                "SELECT_NETWORK 1" => {
                    TOLD.store(true, Ordering::Relaxed);
                    "OK\n".into()
                }
                _ => "OK\n".into(),
            })
        });
        let started = Instant::now();
        let error = join_by(&ctrl, "Cafe", Some("password1")).unwrap_err();
        assert!(error.to_string().contains("stopped"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(2), "the join waited out its 30 s");
        ctrl.sock.send(b"TEST-DONE").unwrap();
        let seen = simulated.join().unwrap();
        let from = seen.iter().position(|c| c == "SELECT_NETWORK 1").unwrap();
        // Its own network gone, the one kept chosen again, the file saved: what a failed join does.
        assert_eq!(seen[from..], ["SELECT_NETWORK 1", "DETACH", "REMOVE_NETWORK 1", "SELECT_NETWORK 0", "SAVE_CONFIG"]);
        assert!(!seen.iter().any(|c| c.starts_with("REMOVE_NETWORK 0")), "the kept network was removed");
    }

    #[test]
    fn a_join_told_to_stop_before_it_starts_changes_nothing() {
        static TOLD: AtomicBool = AtomicBool::new(true);
        let (ctrl, simulated) = peer(&TOLD, |_| Some("OK\n".into()));
        assert!(join_by(&ctrl, "Cafe", Some("password1")).unwrap_err().to_string().contains("stopped"));
        ctrl.sock.send(b"TEST-DONE").unwrap();
        assert!(simulated.join().unwrap().is_empty());
    }

    #[test]
    fn a_wait_for_events_ends_soon_after_a_stop_and_the_cleanup_waits_less() {
        static TOLD: AtomicBool = AtomicBool::new(false);
        let (client, _server) = UnixDatagram::pair().unwrap();
        let ctrl = Ctrl { sock: client, path: PathBuf::new(), stop: &TOLD };
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            TOLD.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        assert_eq!(ctrl.event(started + Duration::from_secs(20)), None);
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
        assert_eq!(ctrl.sock.read_timeout().unwrap(), Some(STOP_REPLY_WAIT));
    }

    #[test]
    fn the_signals_that_end_the_command_ask_it_to_stop() {
        stop_on_signals();
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            STOP.store(false, Ordering::Relaxed);
            // SAFETY: raise sends the signal to this thread, whose handler is the one just set.
            unsafe { libc::raise(signal) };
            assert!(STOP.load(Ordering::Relaxed), "signal {signal} did not ask for a stop");
        }
        STOP.store(false, Ordering::Relaxed);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            // SAFETY: the default action again, for the rest of the test run.
            unsafe { libc::signal(signal, libc::SIG_DFL) };
        }
    }

    #[test]
    fn a_failed_password_change_preserves_and_reconnects_the_saved_network() {
        let (client, server) = UnixDatagram::pair().unwrap();
        server.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let simulated = std::thread::spawn(move || {
            let mut networks = std::collections::BTreeSet::from(["0".to_owned()]);
            let mut selected = "0".to_owned();
            let mut buffer = [0; 1024];
            loop {
                let n = server.recv(&mut buffer).unwrap();
                let command = std::str::from_utf8(&buffer[..n]).unwrap();
                let reply = match command {
                    "TEST-DONE" => break,
                    "LIST_NETWORKS" => "network id / ssid / bssid / flags\n0\tHome\tany\t[CURRENT]\n",
                    "ADD_NETWORK" => { networks.insert("1".into()); "1\n" }
                    "STATUS" => "wpa_state=COMPLETED\nid=0\nip_address=192.0.2.1\n",
                    "REMOVE_NETWORK all" => { networks.clear(); "OK\n" }
                    _ if command.starts_with("REMOVE_NETWORK ") => { networks.remove(&command[15..]); "OK\n" }
                    _ if command.starts_with("SELECT_NETWORK ") => { selected = command[15..].into(); "OK\n" }
                    _ => "OK\n",
                };
                server.send(reply.as_bytes()).unwrap();
                if command == "SELECT_NETWORK 1" {
                    // A previous connection's event can still be waiting beside the new one's.
                    server.send(b"<3>CTRL-EVENT-CONNECTED - Connection to 00:11:22:33:44:55 completed [id=0 id_str=]").unwrap();
                    server.send(b"<3>CTRL-EVENT-SSID-TEMP-DISABLED id=1 ssid=\"Home\" reason=WRONG_KEY").unwrap();
                }
            }
            (networks, selected)
        });
        let ctrl = Ctrl { sock: client, path: PathBuf::new(), stop: &IDLE };
        let connected = join_by(&ctrl, "Home", Some("wrong-password")).unwrap();
        ctrl.sock.send(b"TEST-DONE").unwrap();
        let (networks, selected) = simulated.join().unwrap();
        assert!(!connected, "a stale event reported the new credentials as connected");
        assert_eq!(networks, std::collections::BTreeSet::from(["0".to_owned()]), "the previous working credentials were lost");
        assert_eq!(selected, "0", "the previous network was left disabled");
    }
}
