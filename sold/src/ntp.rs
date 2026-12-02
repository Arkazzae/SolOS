//! The time from an NTP server (SNTP, RFC 4330). The board has no clock:
//! after a boot it does not know the date, and HTTPS cannot check a
//! certificate without one.

use std::error::Error;
use std::io::Read;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SERVER: &str = "pool.ntp.org:123";
/// Seconds from 1900, where NTP counts from, to 1970.
const NTP_TO_UNIX: u64 = 2_208_988_800;
/// A clock before this (2026-01-01, earlier than any build of this) is surely
/// wrong: a board without a clock starts in 1970.
const SANE: u64 = 1_767_225_600;

/// The request: a client's packet (version 4, no leap warning) whose transmit timestamp is `origin`,
/// which the server copies into its answer.
fn request(origin: &[u8; 8]) -> [u8; 48] {
    let mut packet = [0u8; 48];
    packet[0] = 0x23;
    packet[40..48].copy_from_slice(origin);
    packet
}

/// A transmit timestamp nobody can guess, so that an answer proves it was made for this request.
fn random_timestamp() -> std::io::Result<[u8; 8]> {
    let mut bytes = [0u8; 8];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// The time in a server's answer to the request that carried `origin`, or None when it is not a
/// usable one: not from a server, not an answer to that request, a server that says its clock is
/// not synchronised (leap indicator 3, stratum 16), a kiss-o'-death (stratum 0) or no time at all.
fn parse(answer: &[u8], origin: &[u8; 8]) -> Option<Duration> {
    if answer.len() < 48 || answer[0] & 7 != 4 || answer[0] >> 6 == 3 || !(1..=15).contains(&answer[1]) {
        return None;
    }
    if answer[24..32] != origin[..] {
        return None;
    }
    let secs = u32::from_be_bytes(answer[40..44].try_into().ok()?) as u64;
    let frac = u32::from_be_bytes(answer[44..48].try_into().ok()?) as u64;
    if secs == 0 {
        return None;
    }
    // From 2036 the seconds wrap; the top bit tells which era (RFC 4330, 3).
    let secs = if secs & 0x8000_0000 == 0 { secs + (1 << 32) } else { secs };
    // Seconds before 1970 are no time of ours.
    Some(Duration::from_secs(secs.checked_sub(NTP_TO_UNIX)?) + Duration::from_nanos(frac * 1_000_000_000 >> 32))
}

/// Asks one address of the server; the answer is moved on by half the round trip. The socket is
/// connected to the server, so no other host's datagram reaches it, and the answer must repeat the
/// request's random transmit timestamp: only the server sets the clock, which certificates are
/// checked against.
fn ask(addr: SocketAddr, wait: Duration) -> Result<Duration, Box<dyn Error>> {
    let socket = UdpSocket::bind(if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    socket.connect(addr)?;
    socket.set_read_timeout(Some(wait))?;
    let origin = random_timestamp()?;
    let sent = Instant::now();
    socket.send(&request(&origin))?;
    let mut answer = [0u8; 48];
    let n = socket.recv(&mut answer)?;
    match parse(&answer[..n], &origin) {
        Some(t) => Ok(t + sent.elapsed() / 2),
        None => Err("no usable time".into()),
    }
}

/// Asks the server's addresses in turn.
pub fn query() -> Result<Duration, Box<dyn Error>> {
    let mut last: Box<dyn Error> = "no address for the NTP server".into();
    for addr in SERVER.to_socket_addrs()? {
        match ask(addr, Duration::from_secs(3)) {
            Ok(t) => return Ok(t),
            Err(e) => last = format!("{addr}: {e}").into(),
        }
    }
    Err(last)
}

fn now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

fn set(t: Duration) -> Result<(), Box<dyn Error>> {
    let ts = libc::timespec { tv_sec: t.as_secs() as _, tv_nsec: t.subsec_nanos() as _ };
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } != 0 {
        return Err(format!("cannot set the clock: {}", std::io::Error::last_os_error()).into());
    }
    if t.as_secs() >= SANE {
        let _ = crate::data::replace(&crate::data::root().join("clock"), format!("{}\n", t.as_secs()).as_bytes());
    }
    Ok(())
}

/// Saves the current time to /data/clock if it is sane.
pub fn save() -> Result<(), Box<dyn Error>> {
    save_at(&crate::data::root().join("clock"), now().as_secs())
}

fn save_at(path: &std::path::Path, secs: u64) -> Result<(), Box<dyn Error>> {
    if secs >= SANE {
        crate::data::replace(path, format!("{secs}\n").as_bytes())?;
        println!("sold: clock saved ({secs})");
    }
    Ok(())
}

/// Restores the system clock from /data/clock if the clock is currently before SANE.
pub fn restore() -> Result<(), Box<dyn Error>> {
    if now().as_secs() >= SANE {
        return Ok(());
    }
    let path = crate::data::root().join("clock");
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let secs: u64 = content.trim().parse()?;
    if secs >= SANE {
        let ts = libc::timespec { tv_sec: secs as _, tv_nsec: 0 };
        if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } != 0 {
            return Err(format!("cannot set the clock: {}", std::io::Error::last_os_error()).into());
        }
        println!("sold: clock restored from {} ({secs})", path.display());
    }
    Ok(())
}

/// Sets the clock to a specific timestamp manually.
pub fn set_manual(secs: u64) -> Result<(), Box<dyn Error>> {
    set(Duration::from_secs(secs))?;
    println!("sold: clock manually set to {secs}");
    Ok(())
}

/// Before the first HTTPS request: when the clock is surely wrong, sets it
/// from NTP.
pub fn ensure() -> Result<(), Box<dyn Error>> {
    if now().as_secs() >= SANE {
        return Ok(());
    }
    set(query().map_err(|e| format!("the clock is not set and NTP did not answer: {e}"))?)
}

/// sold time: sets the clock from NTP; with dry, only shows how far off it is.
pub fn run(dry: bool) -> Result<(), Box<dyn Error>> {
    let t = query()?;
    let off = t.as_secs_f64() - now().as_secs_f64();
    if dry {
        println!("sold: NTP time {} (unix), the clock is off by {off:+.3} s", t.as_secs());
    } else {
        set(t)?;
        println!("sold: clock set from NTP, it was off by {off:+.3} s");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the request carried, in the answers made here.
    const ORIGIN: [u8; 8] = [0x5a, 0x01, 0xc3, 0x77, 0x10, 0xee, 0x42, 0x9d];

    fn answer(mode: u8, stratum: u8, secs: u32, frac: u32) -> [u8; 48] {
        let mut a = [0u8; 48];
        a[0] = 0x20 | mode;
        a[1] = stratum;
        a[24..32].copy_from_slice(&ORIGIN);
        a[40..44].copy_from_slice(&secs.to_be_bytes());
        a[44..48].copy_from_slice(&frac.to_be_bytes());
        a
    }

    #[test]
    fn the_request_carries_the_timestamp_to_repeat() {
        let packet = request(&ORIGIN);
        assert_eq!(packet[0], 0x23, "version 4, client");
        assert_eq!(packet[40..48], ORIGIN);
        assert!(packet[1..40].iter().all(|&b| b == 0));
        assert_ne!(random_timestamp().unwrap(), random_timestamp().unwrap());
    }

    #[test]
    fn reads_the_transmit_time() {
        // 2026-01-01 00:00:00.5 UTC.
        let t = parse(&answer(4, 2, (SANE + NTP_TO_UNIX) as u32, 1 << 31), &ORIGIN).unwrap();
        assert_eq!(t, Duration::from_secs(SANE) + Duration::from_millis(500));
    }

    #[test]
    fn counts_the_era_after_2036() {
        // 0x00000010 seconds after the 2036 wrap.
        let t = parse(&answer(4, 2, 0x10, 0), &ORIGIN).unwrap();
        assert_eq!(t.as_secs(), (1u64 << 32) + 0x10 - NTP_TO_UNIX);
    }

    #[test]
    fn refuses_what_is_not_a_server_time() {
        assert_eq!(parse(&answer(3, 2, 0xe000_0000, 0), &ORIGIN), None);
        assert_eq!(parse(&answer(4, 0, 0xe000_0000, 0), &ORIGIN), None);
        assert_eq!(parse(&answer(4, 2, 0, 0), &ORIGIN), None);
        assert_eq!(parse(&[0x24; 20], &ORIGIN), None);
    }

    #[test]
    fn refuses_an_answer_to_another_request() {
        let good = answer(4, 2, 0xe000_0000, 0);
        assert!(parse(&good, &ORIGIN).is_some());
        let mut other = ORIGIN;
        other[7] ^= 1;
        assert_eq!(parse(&good, &other), None);
        // A packet that repeats nothing (a server that does not copy it, or one made up).
        let mut blank = good;
        blank[24..32].fill(0);
        assert_eq!(parse(&blank, &ORIGIN), None);
    }

    #[test]
    fn refuses_a_server_that_has_no_time_itself() {
        let mut unsynchronised = answer(4, 2, 0xe000_0000, 0);
        unsynchronised[0] |= 0xc0; // leap indicator 3
        assert_eq!(parse(&unsynchronised, &ORIGIN), None);
        // A pending leap second is still a time.
        let mut leap = answer(4, 2, 0xe000_0000, 0);
        leap[0] |= 0x40;
        assert!(parse(&leap, &ORIGIN).is_some());
        for (stratum, usable) in [(0, false), (1, true), (15, true), (16, false), (17, false), (255, false)] {
            assert_eq!(parse(&answer(4, stratum, 0xe000_0000, 0), &ORIGIN).is_some(), usable, "stratum {stratum}");
        }
    }

    #[test]
    fn seconds_before_1970_are_no_time() {
        // From 0x80000000 on the seconds are in the first era, which has 1970 at NTP_TO_UNIX.
        assert_eq!(parse(&answer(4, 2, 0x8000_0000, 0), &ORIGIN), None);
        assert_eq!(parse(&answer(4, 2, (NTP_TO_UNIX - 1) as u32, 0), &ORIGIN), None);
        assert_eq!(parse(&answer(4, 2, NTP_TO_UNIX as u32, 0), &ORIGIN), Some(Duration::ZERO));
    }

    /// A server on the loopback that gets one request and lets `reply` answer it: with the request's
    /// transmit timestamp and the client's address.
    fn serve(reply: impl FnOnce(&UdpSocket, [u8; 8], SocketAddr) + Send + 'static) -> SocketAddr {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        server.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let at = server.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut packet = [0u8; 48];
            let Ok((_, client)) = server.recv_from(&mut packet) else { return };
            reply(&server, packet[40..48].try_into().unwrap(), client);
        });
        at
    }

    fn answer_to(origin: [u8; 8]) -> [u8; 48] {
        let mut a = answer(4, 2, (SANE + NTP_TO_UNIX) as u32, 0);
        a[24..32].copy_from_slice(&origin);
        a
    }

    #[test]
    fn only_the_server_asked_sets_the_time() {
        let wait = Duration::from_millis(400);
        let server = serve(|socket, origin, client| {
            socket.send_to(&answer_to(origin), client).unwrap();
        });
        assert_eq!(ask(server, wait).unwrap().as_secs(), SANE);
        // An answer that repeats some other timestamp.
        let server = serve(|socket, mut origin, client| {
            origin[0] ^= 0x80;
            socket.send_to(&answer_to(origin), client).unwrap();
        });
        assert!(ask(server, wait).unwrap_err().to_string().contains("no usable time"));
        // A host that is not the server answers perfectly (it knows the timestamp, say): the
        // socket is connected to the server, so the datagram never arrives.
        let server = serve(|_, origin, client| {
            let stranger = UdpSocket::bind("127.0.0.1:0").unwrap();
            stranger.send_to(&answer_to(origin), client).unwrap();
        });
        assert!(ask(server, wait).is_err(), "another host's answer was taken");
    }

    #[test]
    fn saves_only_sane_clock_values() {
        let dir = crate::data::scratch("clock");
        let path = dir.join("clock");
        save_at(&path, SANE - 1).unwrap();
        assert!(!path.exists());
        save_at(&path, SANE + 123).unwrap();
        let saved = format!("{}\n", SANE + 123);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
        save_at(&path, 0).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
