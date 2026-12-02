//! sold cec status | wake [--input] | standby | lang: the TV over HDMI-CEC,
//! through the kernel's CEC framework (/dev/cec0, which vc4's HDMI has). The
//! console takes a playback device's logical address once, named Sol, and
//! then: status says whether a TV answers on the cable (`cec yes A.B.C.D`,
//! the console's physical address, or `cec no`); wake turns the TV on (Image
//! View On) and with --input makes the console what it shows (Active
//! Source); standby puts the TV to sleep; lang asks the language of its menu
//! (`lang pol`, or `lang -` when it does not say).
//!
//! The TV's remote: the address is taken with RC passthrough, so the kernel
//! turns the remote's keys the TV sends (User Control Pressed and Released)
//! into key presses on vc4's CEC input device, which solui reads like a
//! pad's. `sold cec follow`, run by solui while a TV answers, stays and
//! answers what the kernel leaves to a follower: Menu Request (the menu is
//! on, which some TVs wait for before they send their remote's keys) and Set
//! Stream Path to the console (it says it is the Active Source).

use std::error::Error;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;

type Res<T> = Result<T, Box<dyn Error>>;

const DEVICE: &str = "/dev/cec0";

/// A message as linux/cec.h has it (struct cec_msg).
#[repr(C)]
#[derive(Default)]
struct Msg {
    tx_ts: u64,
    rx_ts: u64,
    len: u32,
    timeout: u32,
    sequence: u32,
    flags: u32,
    msg: [u8; 16],
    reply: u8,
    rx_status: u8,
    tx_status: u8,
    tx_arb_lost_cnt: u8,
    tx_nack_cnt: u8,
    tx_low_drive_cnt: u8,
    tx_error_cnt: u8,
}

/// The adapter's logical addresses (struct cec_log_addrs).
#[repr(C)]
#[derive(Default)]
struct LogAddrs {
    log_addr: [u8; 4],
    log_addr_mask: u16,
    cec_version: u8,
    num_log_addrs: u8,
    vendor_id: u32,
    flags: u32,
    osd_name: [u8; 15],
    primary_device_type: [u8; 4],
    log_addr_type: [u8; 4],
    all_device_types: [u8; 4],
    features: [[u8; 12]; 4],
}

const _: () = assert!(size_of::<Msg>() == 56 && size_of::<LogAddrs>() == 92);

/// An ioctl's number on 'a', the CEC framework's: _IOR is 2, _IOWR 3.
const fn ioc(dir: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | (0x61 << 8) | nr
}

const G_PHYS_ADDR: u32 = ioc(2, 1, 2);
const G_LOG_ADDRS: u32 = ioc(2, 3, size_of::<LogAddrs>());
const S_LOG_ADDRS: u32 = ioc(3, 4, size_of::<LogAddrs>());
const TRANSMIT: u32 = ioc(3, 5, size_of::<Msg>());
const RECEIVE: u32 = ioc(3, 6, size_of::<Msg>());
const S_MODE: u32 = ioc(1, 9, 4);
/// The flags taken with the address: unregistered when every playback
/// address is taken, and the remote's keys to the input device.
const ALLOW_UNREG_FALLBACK: u32 = 1;
const ALLOW_RC_PASSTHRU: u32 = 2;
/// A follower beside the kernel, which still sends as it is asked.
const MODE_INITIATOR: u32 = 0x01;
const MODE_FOLLOWER: u32 = 0x10;

/// The TV's logical address, and all devices'.
const TV: u8 = 0;
const ALL: u8 = 0xf;
/// No physical address: nothing on the HDMI cable.
const NO_ADDRESS: u16 = 0xffff;

// Messages, and what the framework says of them.
const IMAGE_VIEW_ON: u8 = 0x04;
const STANDBY: u8 = 0x36;
const ACTIVE_SOURCE: u8 = 0x82;
const GET_MENU_LANGUAGE: u8 = 0x91;
const SET_STREAM_PATH: u8 = 0x86;
const MENU_REQUEST: u8 = 0x8d;
const MENU_STATUS: u8 = 0x8e;
const MENU_ACTIVATED: u8 = 0x00;
const SET_MENU_LANGUAGE: u8 = 0x32;
const TX_OK: u8 = 1;
const RX_OK: u8 = 1;

pub fn status() -> Res<()> {
    // No adapter, no cable, or a TV that does not answer: the same for the frontend.
    let found = match open() {
        Ok(f) => phys(&f).ok().filter(|&pa| pa != NO_ADDRESS).and_then(|pa| {
            let from = claim(&f).ok()?;
            send(&f, from, TV, &[], 0).ok().filter(|m| m.tx_status & TX_OK != 0).map(|_| pa)
        }),
        Err(_) => None,
    };
    match found {
        Some(pa) => println!("cec yes {}.{}.{}.{}", pa >> 12, pa >> 8 & 0xf, pa >> 4 & 0xf, pa & 0xf),
        None => println!("cec no"),
    }
    Ok(())
}

pub fn wake(input: bool) -> Res<()> {
    let f = open()?;
    let from = claim(&f)?;
    sent(send(&f, from, TV, &[IMAGE_VIEW_ON], 0)?, "Image View On")?;
    if input {
        let pa = phys(&f)?;
        sent(send(&f, from, ALL, &[ACTIVE_SOURCE, (pa >> 8) as u8, pa as u8], 0)?, "Active Source")?;
    }
    Ok(())
}

pub fn standby() -> Res<()> {
    let f = open()?;
    let from = claim(&f)?;
    sent(send(&f, from, TV, &[STANDBY], 0)?, "Standby")
}

pub fn lang() -> Res<()> {
    let f = open()?;
    let from = claim(&f)?;
    let m = send(&f, from, TV, &[GET_MENU_LANGUAGE], SET_MENU_LANGUAGE)?;
    let said = m.rx_status & RX_OK != 0 && m.len >= 5;
    let lang = if said { String::from_utf8_lossy(&m.msg[2..5]).to_lowercase() } else { "-".into() };
    println!("lang {lang}");
    Ok(())
}

/// Answers the TV for the console until killed, or until solui, which
/// starts it, goes: Menu Request and Set Stream Path (answer).
pub fn follow() -> Res<()> {
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) };
    if unsafe { libc::getppid() } == 1 {
        return Ok(());
    }
    let f = open()?;
    let me = claim(&f)?;
    ioctl(&f, S_MODE, &mut (MODE_INITIATOR | MODE_FOLLOWER))?;
    println!("following as {me}");
    loop {
        let mut m = Msg::default();
        // SAFETY: CEC_RECEIVE fills a struct cec_msg, waiting for one.
        if unsafe { libc::ioctl(f.as_raw_fd(), RECEIVE as _, &mut m as *mut Msg) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("{DEVICE}: {e}").into());
        }
        let len = (m.len as usize).min(m.msg.len());
        // The address now, and the physical one: the TV may have changed, or be off.
        let now = claim(&f).and_then(|me| Ok((me, phys(&f)?)));
        let answered = now.and_then(|(me, pa)| match answer(&m.msg[..len], me, pa) {
            Some((to, payload)) => sent(send(&f, me, to, &payload, 0)?, "answer"),
            None => Ok(()),
        });
        if let Err(e) = answered {
            eprintln!("sold: cec follow: {e}");
        }
    }
}

/// What the console answers to a message the kernel leaves it, as it is
/// (the console at logical address `me`, physical `pa`): to whom, and what.
fn answer(msg: &[u8], me: u8, pa: u16) -> Option<(u8, Vec<u8>)> {
    let (&head, &[opcode, ref rest @ ..]) = (msg.first()?, msg.get(1..)?) else { return None };
    let (from, to) = (head >> 4, head & 0xf);
    match (opcode, rest) {
        // Its menu is on: the TV sends the remote's keys.
        (MENU_REQUEST, [_]) if to == me => Some((from, vec![MENU_STATUS, MENU_ACTIVATED])),
        // The TV shows this input: the console says it is the source.
        (SET_STREAM_PATH, &[hi, lo]) if to == ALL && u16::from_be_bytes([hi, lo]) == pa => {
            Some((ALL, vec![ACTIVE_SOURCE, hi, lo]))
        }
        _ => None,
    }
}

fn open() -> Res<File> {
    OpenOptions::new().read(true).write(true).open(DEVICE).map_err(|e| format!("{DEVICE}: {e}").into())
}

fn ioctl<T>(f: &File, request: u32, arg: &mut T) -> Res<()> {
    if unsafe { libc::ioctl(f.as_raw_fd(), request as _, arg as *mut T) } != 0 {
        return Err(format!("{DEVICE}: {}", std::io::Error::last_os_error()).into());
    }
    Ok(())
}

/// The console's physical address on the cable, from the TV's EDID.
fn phys(f: &File) -> Res<u16> {
    let mut pa = 0u16;
    ioctl(f, G_PHYS_ADDR, &mut pa)?;
    Ok(pa)
}

/// The console's logical address: a playback device's, taken the first time
/// (it stays the adapter's after this ends), else unregistered. One taken
/// without the remote's keys (by a sold from before them) is given up and
/// taken again with them.
fn claim(f: &File) -> Res<u8> {
    let mut have = LogAddrs::default();
    ioctl(f, G_LOG_ADDRS, &mut have)?;
    if have.num_log_addrs > 0 && have.flags & ALLOW_RC_PASSTHRU != 0 {
        return Ok(have.log_addr[0]);
    }
    if have.num_log_addrs > 0 {
        ioctl(f, S_LOG_ADDRS, &mut LogAddrs::default())?;
    }
    let mut la = LogAddrs {
        cec_version: 5,
        num_log_addrs: 1,
        vendor_id: 0xffff_ffff,
        flags: ALLOW_UNREG_FALLBACK | ALLOW_RC_PASSTHRU,
        primary_device_type: [4, 0, 0, 0],
        log_addr_type: [3, 0, 0, 0],
        all_device_types: [0x10, 0, 0, 0],
        ..LogAddrs::default()
    };
    la.osd_name[..3].copy_from_slice(b"Sol");
    ioctl(f, S_LOG_ADDRS, &mut la)?;
    Ok(la.log_addr[0])
}

/// Sends a message, and waits up to a second for the answer when there is
/// one to wait for. No payload is a poll: whether anyone is there.
fn send(f: &File, from: u8, to: u8, payload: &[u8], reply: u8) -> Res<Msg> {
    let mut m = Msg { len: 1 + payload.len() as u32, reply, timeout: if reply != 0 { 1000 } else { 0 }, ..Msg::default() };
    m.msg[0] = from << 4 | to;
    m.msg[1..=payload.len()].copy_from_slice(payload);
    ioctl(f, TRANSMIT, &mut m)?;
    Ok(m)
}

fn sent(m: Msg, what: &str) -> Res<()> {
    if m.tx_status & TX_OK == 0 {
        return Err(format!("{what}: not acknowledged (tx_status {:#x})", m.tx_status).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The menu is on when the TV asks, to the TV; Set Stream Path to the
    /// console's address makes it the Active Source, to everyone; the rest,
    /// and what is for others, gets no answer.
    #[test]
    fn answers_the_tv() {
        assert_eq!(answer(&[0x04, MENU_REQUEST, 0x02], 4, 0x1000), Some((TV, vec![MENU_STATUS, MENU_ACTIVATED])));
        assert_eq!(answer(&[0x08, MENU_REQUEST, 0x02], 4, 0x1000), None);
        assert_eq!(answer(&[0x0f, SET_STREAM_PATH, 0x10, 0x00], 4, 0x1000), Some((ALL, vec![ACTIVE_SOURCE, 0x10, 0x00])));
        assert_eq!(answer(&[0x0f, SET_STREAM_PATH, 0x20, 0x00], 4, 0x1000), None);
        assert_eq!(answer(&[0x04, STANDBY], 4, 0x1000), None);
        assert_eq!(answer(&[0x04], 4, 0x1000), None);
    }
}
