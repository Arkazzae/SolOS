//! Virtual Xbox pads for tests on the console, two or more players without
//! the hardware: N uinput devices with a stick, a hat and the Xbox pad's
//! buttons, named as hid_microsoft names the pad, each with its own place
//! (phys sol-pad-N), so Input knows a pad gone and back as the same. It
//! reads what to do on standard input, a line each:
//!
//!   N KEY        pad N presses KEY: a b x y lb rb lt rt view menu guide,
//!                or up down left right on its d-pad (a hat)
//!   N hold KEY MS   holds it that long
//!   N down KEY   holds it until N up KEY (while other lines go on)
//!   N gone       the pad goes, as one turned off
//!   N back       it comes back
//!   sleep MS
//!
//! Built for the Pi as tools/pi-build.sh builds solui, with --example pads.
//!
//!   pads N < commands

use std::ffi::c_int;
use std::io::BufRead;
use std::os::fd::OwnedFd;
use std::time::Duration;

use rustix::fs::{Mode, OFlags};
use rustix::ioctl::{IntegerSetter, Setter, ioctl, opcode};

// linux/uinput.h and linux/input-event-codes.h.
const UI_DEV_CREATE: u32 = opcode::none(b'U', 1);
const UI_SET_EVBIT: u32 = opcode::write::<c_int>(b'U', 100);
const UI_SET_KEYBIT: u32 = opcode::write::<c_int>(b'U', 101);
const UI_SET_ABSBIT: u32 = opcode::write::<c_int>(b'U', 103);
const UI_SET_PHYS: u32 = opcode::write::<*const u8>(b'U', 108);
const UI_DEV_SETUP: u32 = opcode::write::<Setup>(b'U', 3);
const UI_ABS_SETUP: u32 = opcode::write::<AbsSetup>(b'U', 4);
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const ABS_RX: u16 = 3;
const ABS_RY: u16 = 4;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;
const BUTTONS: [(&str, u16); 11] = [
    ("a", 0x130),
    ("b", 0x131),
    ("x", 0x133),
    ("y", 0x134),
    ("lb", 0x136),
    ("rb", 0x137),
    ("lt", 0x138),
    ("rt", 0x139),
    ("view", 0x13a),
    ("menu", 0x13b),
    ("guide", 0x13c),
];

/// struct uinput_setup.
#[repr(C)]
struct Setup {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
    name: [u8; 80],
    ff_effects_max: u32,
}

/// struct uinput_abs_setup: an axis and its struct input_absinfo.
#[repr(C)]
struct AbsSetup {
    code: u16,
    _pad: u16,
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

/// A uinput ioctl that reads a struct through its argument.
fn set<const OPCODE: u32, T>(fd: &OwnedFd, value: T) {
    // SAFETY: UI_DEV_SETUP and UI_ABS_SETUP read a value of this type.
    unsafe { ioctl(fd, Setter::<OPCODE, T>::new(value)) }.unwrap_or_else(|e| panic!("uinput {OPCODE:#x}: {e}"));
}

/// One whose argument is the value itself: a bit's number (UI_SET_*BIT).
fn bit<const OPCODE: u32>(fd: &OwnedFd, value: u16) {
    // SAFETY: the UI_SET_*BIT ioctls take the bit's number as their argument.
    unsafe { ioctl(fd, IntegerSetter::<OPCODE>::new_usize(value.into())) }
        .unwrap_or_else(|e| panic!("uinput {OPCODE:#x}: {e}"));
}

/// Pad n (from 1), created.
fn create(n: usize) -> OwnedFd {
    let fd = rustix::fs::open("/dev/uinput", OFlags::WRONLY | OFlags::CLOEXEC, Mode::empty()).expect("/dev/uinput");
    bit::<UI_SET_EVBIT>(&fd, EV_KEY);
    bit::<UI_SET_EVBIT>(&fd, EV_ABS);
    for (_, code) in BUTTONS {
        bit::<UI_SET_KEYBIT>(&fd, code);
    }
    for code in [ABS_X, ABS_Y, ABS_RX, ABS_RY, ABS_HAT0X, ABS_HAT0Y] {
        bit::<UI_SET_ABSBIT>(&fd, code);
        let (minimum, maximum) = if code >= ABS_HAT0X { (-1, 1) } else { (0, 65535) };
        let value = (minimum + maximum) / 2;
        let abs = AbsSetup { code, _pad: 0, value, minimum, maximum, fuzz: 0, flat: 0, resolution: 0 };
        set::<UI_ABS_SETUP, AbsSetup>(&fd, abs);
    }
    let phys = format!("sol-pad-{n}\0");
    // SAFETY: UI_SET_PHYS reads the NUL-ended string its argument points to.
    unsafe { ioctl(&fd, IntegerSetter::<UI_SET_PHYS>::new_pointer(phys.as_ptr().cast_mut().cast())) }.expect("UI_SET_PHYS");
    let mut name = [0u8; 80];
    let label = b"Xbox Wireless Controller";
    name[..label.len()].copy_from_slice(label);
    let setup = Setup { bustype: 0x05, vendor: 0x045e, product: 0x0b13, version: 1, name, ff_effects_max: 0 };
    set::<UI_DEV_SETUP, Setup>(&fd, setup);
    // SAFETY: UI_DEV_CREATE takes no argument.
    unsafe { ioctl(&fd, rustix::ioctl::NoArg::<UI_DEV_CREATE>::new()) }.expect("UI_DEV_CREATE");
    fd
}

/// An event, then a report.
fn emit(fd: &OwnedFd, kind: u16, code: u16, value: i32) {
    let event = |kind: u16, code: u16, value: i32| {
        let mut e = [0u8; 2 * size_of::<std::ffi::c_long>() + 8];
        let at = 2 * size_of::<std::ffi::c_long>();
        e[at..at + 2].copy_from_slice(&kind.to_ne_bytes());
        e[at + 2..at + 4].copy_from_slice(&code.to_ne_bytes());
        e[at + 4..].copy_from_slice(&value.to_ne_bytes());
        e
    };
    rustix::io::write(fd, &event(kind, code, value)).expect("event");
    rustix::io::write(fd, &event(EV_SYN, 0, 0)).expect("report");
}

/// KEY held down (true) or let go: a button, or the hat's direction.
fn key(fd: &OwnedFd, name: &str, down: bool) {
    let hat = match name {
        "left" => Some((ABS_HAT0X, -1)),
        "right" => Some((ABS_HAT0X, 1)),
        "up" => Some((ABS_HAT0Y, -1)),
        "down" => Some((ABS_HAT0Y, 1)),
        _ => None,
    };
    if let Some((axis, way)) = hat {
        emit(fd, EV_ABS, axis, if down { way } else { 0 });
    } else if let Some(&(_, code)) = BUTTONS.iter().find(|(n, _)| *n == name) {
        emit(fd, EV_KEY, code, i32::from(down));
    } else {
        eprintln!("pads: no key {name}");
    }
}

fn main() {
    let count: usize = std::env::args().nth(1).and_then(|n| n.parse().ok()).unwrap_or(2);
    let mut pads: Vec<Option<OwnedFd>> = (1..=count).map(|n| Some(create(n))).collect();
    eprintln!("pads: {count} created");
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let words: Vec<&str> = line.split_whitespace().collect();
        let ms = |w: Option<&&str>| Duration::from_millis(w.and_then(|w| w.parse().ok()).unwrap_or(100));
        match words[..] {
            ["sleep", t] => std::thread::sleep(ms(Some(&t))),
            [n, ref rest @ ..] => {
                let Some(i) = n.parse::<usize>().ok().filter(|&n| (1..=pads.len()).contains(&n)).map(|n| n - 1) else {
                    eprintln!("pads: no pad {n}");
                    continue;
                };
                match rest {
                    ["gone"] => pads[i] = None,
                    ["back"] => pads[i] = Some(create(i + 1)),
                    [what, ..] if pads[i].is_none() => eprintln!("pads: pad {n} is gone ({what})"),
                    ["hold", name, t] => {
                        let fd = pads[i].as_ref().unwrap();
                        key(fd, name, true);
                        std::thread::sleep(ms(Some(t)));
                        key(fd, name, false);
                    }
                    ["down", name] => key(pads[i].as_ref().unwrap(), name, true),
                    ["up", name] => key(pads[i].as_ref().unwrap(), name, false),
                    [name] => {
                        let fd = pads[i].as_ref().unwrap();
                        key(fd, name, true);
                        std::thread::sleep(Duration::from_millis(60));
                        key(fd, name, false);
                    }
                    _ => eprintln!("pads: {line}?"),
                }
            }
            [] => {}
        }
        eprintln!("pads: {line}");
    }
}
