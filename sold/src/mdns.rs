//! sol.local on the home network, for the web panel (web.rs): a multicast
//! DNS responder (RFC 6762) that answers the console's own name alone, with
//! its IPv4 address. The image has no avahi; this is all the panel needs.

use std::ffi::CStr;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::os::fd::FromRawFd;
use std::time::Duration;

const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const PORT: u16 = 5353;
/// sol.local, as DNS writes names.
const NAME: &[u8] = b"\x03sol\x05local\x00";

/// The console's IPv4 address on the home network: Wi-Fi's, else the
/// cable's (a Pi 5), else any but the loopback's.
pub fn address() -> Option<Ipv4Addr> {
    let mut found: Vec<(String, Ipv4Addr)> = Vec::new();
    // SAFETY: getifaddrs' list is read while it lives and freed once.
    unsafe {
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut list) != 0 {
            return None;
        }
        let mut at = list;
        while let Some(ifa) = at.as_ref() {
            let flags = ifa.ifa_flags;
            let up = flags & libc::IFF_UP as u32 != 0 && flags & libc::IFF_LOOPBACK as u32 == 0;
            if up && !ifa.ifa_addr.is_null() && i32::from((*ifa.ifa_addr).sa_family) == libc::AF_INET {
                let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
                found.push((name, Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr))));
            }
            at = ifa.ifa_next;
        }
        libc::freeifaddrs(list);
    }
    let named = |want: &str| found.iter().find(|(name, _)| name == want);
    named("wlan0").or_else(|| named("eth0")).or(found.first()).map(|&(_, ip)| ip)
}

/// Answers for sol.local from now on, in a thread of its own.
pub fn answer(ip: Ipv4Addr) {
    std::thread::spawn(move || {
        if let Err(e) = serve(ip) {
            eprintln!("sold web: mdns: {e}");
        }
    });
}

fn serve(ip: Ipv4Addr) -> io::Result<()> {
    let sock = socket(ip)?;
    sock.join_multicast_v4(&GROUP, &ip)?;
    sock.set_multicast_ttl_v4(255)?;
    // Announced twice, a second apart, so caches that knew another address
    // forget it (RFC 6762, 8.3).
    let announce = response(None, ip);
    for _ in 0..2 {
        sock.send_to(&announce, (GROUP, PORT))?;
        std::thread::sleep(Duration::from_secs(1));
    }
    let mut buf = [0u8; 1500];
    loop {
        let (n, from) = sock.recv_from(&mut buf)?;
        let Some((id, unicast)) = asks(&buf[..n]) else { continue };
        let _ = match from {
            // A plain resolver's question, from its own port: answered to it,
            // as DNS answers, with its id and question.
            SocketAddr::V4(v4) if v4.port() != PORT => sock.send_to(&response(Some(id), ip), from),
            _ if unicast => sock.send_to(&response(None, ip), from),
            _ => sock.send_to(&response(None, ip), (GROUP, PORT)),
        };
    }
}

/// A UDP socket on port 5353 that shares it with any other responder and
/// sends to the group through the interface with this address (a network
/// may have no default route for multicast).
fn socket(ip: Ipv4Addr) -> io::Result<UdpSocket> {
    // SAFETY: the descriptor is owned by the UdpSocket from its creation on.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let sock = UdpSocket::from_raw_fd(fd);
        let one: libc::c_int = 1;
        let size = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_REUSEADDR, (&one as *const libc::c_int).cast(), size);
        let via = libc::in_addr { s_addr: u32::from(ip).to_be() };
        let size = std::mem::size_of::<libc::in_addr>() as libc::socklen_t;
        libc::setsockopt(fd, libc::IPPROTO_IP, libc::IP_MULTICAST_IF, (&via as *const libc::in_addr).cast(), size);
        let addr = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: PORT.to_be(),
            sin_addr: libc::in_addr { s_addr: 0 },
            sin_zero: [0; 8],
        };
        let size = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        if libc::bind(fd, (&addr as *const libc::sockaddr_in).cast(), size) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(sock)
    }
}

/// When a query asks for sol.local's IPv4 address: its id, and whether it
/// wants the answer sent to it rather than to the group.
fn asks(msg: &[u8]) -> Option<(u16, bool)> {
    // A response, or no question.
    if msg.len() < 12 || msg[2] & 0x80 != 0 {
        return None;
    }
    let id = u16::from_be_bytes([msg[0], msg[1]]);
    let questions = u16::from_be_bytes([msg[4], msg[5]]);
    let mut at = 12;
    for _ in 0..questions {
        let ours = name_at(msg, &mut at)?;
        let field = |i: usize| msg.get(at + i..at + i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
        let (kind, class) = (field(0)?, field(2)?);
        at += 4;
        // A or ANY, in IN; the class's top bit asks for a unicast answer.
        if ours && (kind == 1 || kind == 255) && class & 0x7fff == 1 {
            return Some((id, class & 0x8000 != 0));
        }
    }
    None
}

/// Reads the name at `at`, moving past it; whether it is sol.local, any
/// case. Compressed names follow their pointers, a few at most.
fn name_at(msg: &[u8], at: &mut usize) -> Option<bool> {
    let mut labels: Vec<u8> = Vec::new();
    let (mut i, mut jumps, mut end) = (*at, 0, None);
    loop {
        let len = *msg.get(i)? as usize;
        if len & 0xc0 == 0xc0 {
            let to = (len & 0x3f) << 8 | *msg.get(i + 1)? as usize;
            end.get_or_insert(i + 2);
            jumps += 1;
            if jumps > 8 {
                return None;
            }
            i = to;
            continue;
        }
        labels.push(len as u8);
        if len == 0 {
            *at = end.unwrap_or(i + 1);
            return Some(labels.eq_ignore_ascii_case(NAME));
        }
        labels.extend_from_slice(msg.get(i + 1..i + 1 + len)?);
        i += 1 + len;
    }
}

/// sol.local's address, for the group (id 0, no question, the cache told to
/// replace what it held), or for a plain resolver (its id and question).
fn response(id: Option<u16>, ip: Ipv4Addr) -> Vec<u8> {
    let mut m = Vec::with_capacity(64);
    m.extend(id.unwrap_or(0).to_be_bytes());
    // A response with authority; one question when echoed, one answer.
    m.extend([0x84, 0x00, 0, u8::from(id.is_some()), 0, 1, 0, 0, 0, 0]);
    if id.is_some() {
        m.extend(NAME);
        m.extend([0, 1, 0, 1]);
    }
    m.extend(NAME);
    let class: u16 = if id.is_some() { 1 } else { 0x8001 };
    m.extend([0, 1]);
    m.extend(class.to_be_bytes());
    // Two minutes, as RFC 6762 has for address records.
    m.extend(120u32.to_be_bytes());
    m.extend([0, 4]);
    m.extend(ip.octets());
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(name: &[u8], kind: u16, class: u16) -> Vec<u8> {
        let mut q = vec![0x12, 0x34, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        q.extend(name);
        q.extend(kind.to_be_bytes());
        q.extend(class.to_be_bytes());
        q
    }

    #[test]
    fn answers_its_own_name_only() {
        assert_eq!(asks(&query(NAME, 1, 1)), Some((0x1234, false)));
        assert_eq!(asks(&query(b"\x03SOL\x05Local\x00", 255, 0x8001)), Some((0x1234, true)));
        assert_eq!(asks(&query(b"\x03pc0\x05local\x00", 1, 1)), None);
        // IPv6 is not asked about.
        assert_eq!(asks(&query(NAME, 28, 1)), None);
        // A second question pointing back at the first name.
        let mut two = query(b"\x03pc0\x05local\x00", 1, 1);
        two[5] = 2;
        two.extend(b"\x03sol\xc0\x10");
        two.extend([0, 1, 0, 1]);
        assert_eq!(asks(&two), Some((0x1234, false)));
        // A response is never answered.
        let mut answer = query(NAME, 1, 1);
        answer[2] = 0x84;
        assert_eq!(asks(&answer), None);
    }

    #[test]
    fn responses_read_back() {
        let ip = Ipv4Addr::new(192, 168, 1, 42);
        let group = response(None, ip);
        assert_eq!(&group[..12], &[0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
        assert_eq!(&group[group.len() - 4..], &ip.octets());
        let plain = response(Some(7), ip);
        assert_eq!(&plain[..6], &[0, 7, 0x84, 0, 0, 1]);
        assert_eq!(plain.len(), group.len() + NAME.len() + 4);
    }
}
