//! What the user asks for, the same from a pad, the TV remote (HDMI-CEC)
//! or a keyboard. Every evdev device is read; they come and go (a pad
//! connects over Bluetooth), and with no hotplug daemon the console learns
//! of new ones by watching /dev/input. A pad's left stick works like its
//! d-pad. A held direction repeats on our own clock, so pad, remote and
//! keyboard feel the same; the kernel's own key repeat is ignored. The menus
//! take every device's buttons; in a game each pad is a player, and the
//! remote and a keyboard play as the first.
//!
//! A pad is known by its id: the Bluetooth address BlueZ gives its HID
//! device as uniq (lowercase, as `sold pad battery` matches it), else where
//! it is plugged in (phys), else its node. The console keeps the pads it
//! knows in an order (Input::order, kept in /data/pads by solui): in the
//! menus the pads connected are players 1 to N in that order, so the one
//! left is always Player 1 and a pad keeps its number from one start to the
//! next. In a game (Input::keep) a pad keeps its player while it plays, its
//! seat waiting for it should it drop, and one that comes takes the first
//! seat no pad sits in. Input::seat sets who plays as whom (Ustaw graczy).

use std::ffi::c_ulong;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Mode, OFlags, inotify};
use rustix::io::Errno;
use rustix::ioctl::{Getter, Opcode, Updater, ioctl, opcode};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Left,
    Right,
    Up,
    Down,
    Accept,
    Back,
    PrevTab,
    NextTab,
    X,
    Y,
    /// LT and RT: a big jump (a page, a letter).
    PrevPage,
    NextPage,
    Menu,
    View,
    /// The Xbox button: the system overlay; held, sleep; held with RB or RT, fast forward in a game
    /// (Input::fast_forward), with LB a quick save (QuickSave), and then neither.
    Guide,
    GuideHold,
    /// The handheld's own keys: its volume (repeating while held), and its power button, pressed
    /// (sleep) or held (the power menu).
    VolumeUp,
    VolumeDown,
    Power,
    PowerHold,
    /// A volume key with the handheld's Menu button held: its screen's brightness. The Menu press
    /// is then not one.
    BrightnessUp,
    BrightnessDown,
    /// Headphones plugged into the handheld's jack, or pulled out (its SW_HEADPHONE_INSERT switch;
    /// also its state as the device opens, and again after a game, which had the input meanwhile).
    JackIn,
    JackOut,
    /// The Xbox button with LB, either first (the handheld's Menu with L1): a new state of the game
    /// saved where it is, without its menu; once a press.
    QuickSave,
}

impl Action {
    /// The action's bit in Input::pad, the buttons as a game holds them.
    pub fn bit(self) -> u32 {
        1 << self as u32
    }

    /// By the names sol-input and the mockup give the buttons.
    pub fn named(name: &str) -> Option<Action> {
        Some(match name {
            "left" => Action::Left,
            "right" => Action::Right,
            "up" => Action::Up,
            "down" => Action::Down,
            "a" => Action::Accept,
            "b" => Action::Back,
            "lb" => Action::PrevTab,
            "rb" => Action::NextTab,
            "x" => Action::X,
            "y" => Action::Y,
            "lt" => Action::PrevPage,
            "rt" => Action::NextPage,
            "menu" => Action::Menu,
            "view" => Action::View,
            "guide" => Action::Guide,
            "guide-hold" => Action::GuideHold,
            "vol+" => Action::VolumeUp,
            "vol-" => Action::VolumeDown,
            "power" => Action::Power,
            "power-hold" => Action::PowerHold,
            "bright+" => Action::BrightnessUp,
            "bright-" => Action::BrightnessDown,
            "jack-in" => Action::JackIn,
            "jack-out" => Action::JackOut,
            "quick-save" => Action::QuickSave,
            _ => return None,
        })
    }
}

const DIR: &str = "/dev/input";
/// A held direction repeats after this, then at this pace.
const REPEAT_DELAY: Duration = Duration::from_millis(400);
const REPEAT_EVERY: Duration = Duration::from_millis(110);
/// How long the Xbox button is held before it means sleep (GuideHold), as
/// in the mockup; let go sooner, it is the Xbox button pressed (Guide).
const HOLD: Duration = Duration::from_millis(700);
/// How long the handheld's power button is held before it means the power menu (PowerHold); let
/// go sooner, it is pressed (Power), which sleeps.
const POWER_HOLD: Duration = Duration::from_millis(1200);

/// struct input_event: the time as two longs, then type, code and value.
const LONG: usize = size_of::<c_ulong>();
const EVENT_SIZE: usize = 2 * LONG + 8;

// From linux/input-event-codes.h.
const EV_SYN: u16 = 0x00;
const SYN_DROPPED: u16 = 0x03;
const KEY_MAX: usize = 0x2ff;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_SW: u16 = 0x05;
const EV_FF: u16 = 0x15;
const SW_HEADPHONE_INSERT: u16 = 0x02;
const FF_RUMBLE: u16 = 0x50;
const KEY_ESC: u16 = 1;
const KEY_BACKSPACE: u16 = 14;
const KEY_ENTER: u16 = 28;
const KEY_UP: u16 = 103;
const KEY_PAGEUP: u16 = 104;
const KEY_LEFT: u16 = 105;
const KEY_RIGHT: u16 = 106;
const KEY_DOWN: u16 = 108;
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;
const KEY_POWER: u16 = 116;
const KEY_PAGEDOWN: u16 = 109;
const KEY_BACK: u16 = 158;
const KEY_EXIT: u16 = 174;
// The buttons of a stick (BTN_JOYSTICK on) and of a pad (BTN_GAMEPAD on, up to BTN_THUMBR).
const BTN_JOYSTICK: u16 = 0x120;
const BTN_THUMBR: u16 = 0x13e;
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
// The Xbox pad's X and Y come as BTN_X and BTN_Y, by their letters (to be
// checked on the hardware, with hid_microsoft over Bluetooth).
const BTN_X: u16 = 0x133;
const BTN_Y: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_TL2: u16 = 0x138;
const BTN_TR2: u16 = 0x139;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_MODE: u16 = 0x13c;
// A keyboard as the mockup reads it: X, Y, Q and E for the bumpers, 1 and 3
// for the triggers, M for Menu, V for View, H for the Xbox button.
const KEY_1: u16 = 2;
const KEY_3: u16 = 4;
const KEY_Q: u16 = 16;
const KEY_E: u16 = 18;
const KEY_Y: u16 = 21;
const KEY_H: u16 = 35;
const KEY_X: u16 = 45;
const KEY_V: u16 = 47;
const KEY_M: u16 = 50;
const KEY_OK: u16 = 0x160;
const KEY_SELECT: u16 = 0x161;
// The TV's remote over HDMI-CEC, as the kernel's rc-cec keymap names the
// keys the TV passes on (sold takes the console's address with RC
// passthrough): its colours as the Xbox pad's (green A, red B, blue X,
// yellow Y), the channel keys as the bumpers, rewind and fast forward as the
// triggers, the menus and play as Menu, the device's root menu and setup as
// the Xbox button.
const KEY_MENU: u16 = 139;
const KEY_SETUP: u16 = 141;
const KEY_PLAYPAUSE: u16 = 164;
const KEY_REWIND: u16 = 168;
const KEY_PLAYCD: u16 = 200;
const KEY_PAUSECD: u16 = 201;
const KEY_FASTFORWARD: u16 = 208;
const KEY_INFO: u16 = 0x166;
const KEY_RED: u16 = 0x18e;
const KEY_GREEN: u16 = 0x18f;
const KEY_YELLOW: u16 = 0x190;
const KEY_BLUE: u16 = 0x191;
const KEY_CHANNELUP: u16 = 0x192;
const KEY_CHANNELDOWN: u16 = 0x193;
const KEY_CONTEXT_MENU: u16 = 0x1b6;
const KEY_ROOT_MENU: u16 = 0x26a;
const KEY_MEDIA_TOP_MENU: u16 = 0x26b;
const BTN_DPAD_UP: u16 = 0x220;
const BTN_DPAD_DOWN: u16 = 0x221;
const BTN_DPAD_LEFT: u16 = 0x222;
const BTN_DPAD_RIGHT: u16 = 0x223;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
// The right stick: RX and RY on xpad and xpadneo, Z and RZ on the
// generic HID driver of an Xbox pad over Bluetooth (whose triggers are
// BRAKE and GAS; on xpad Z and RZ are the triggers, so RX decides).
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_GAS: u16 = 0x09;
const ABS_BRAKE: u16 = 0x0a;

/// struct input_absinfo, what EVIOCGABS reads.
#[repr(C)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

const EVIOCGABS_X: Opcode = opcode::read::<AbsInfo>(b'E', 0x40 + ABS_X as u8);
const EVIOCGABS_Y: Opcode = opcode::read::<AbsInfo>(b'E', 0x40 + ABS_Y as u8);
const EVIOCGABS_Z: Opcode = opcode::read::<AbsInfo>(b'E', 0x40 + ABS_Z as u8);
const EVIOCGABS_RX: Opcode = opcode::read::<AbsInfo>(b'E', 0x40 + ABS_RX as u8);
const EVIOCGABS_RY: Opcode = opcode::read::<AbsInfo>(b'E', 0x40 + ABS_RY as u8);
const EVIOCGABS_RZ: Opcode = opcode::read::<AbsInfo>(b'E', 0x40 + ABS_RZ as u8);
const EVIOCGABS_GAS: Opcode = opcode::read::<AbsInfo>(b'E', 0x40 + ABS_GAS as u8);
const EVIOCGABS_BRAKE: Opcode = opcode::read::<AbsInfo>(b'E', 0x40 + ABS_BRAKE as u8);
const EVIOCGABS_HAT0X: Opcode = opcode::read::<AbsInfo>(b'E', 0x40 + ABS_HAT0X as u8);
const EVIOCGABS_HAT0Y: Opcode = opcode::read::<AbsInfo>(b'E', 0x40 + ABS_HAT0Y as u8);

/// A device's keys, a bit each, as EVIOCGKEY (the ones down now) gives them.
const KEY_BYTES: usize = KEY_MAX / 8 + 1;
type Keys = [u8; KEY_BYTES];
const EVIOCGKEY: Opcode = opcode::read::<Keys>(b'E', 0x18);

/// One axis' value now, if the device has the axis.
fn abs_value<const OPCODE: Opcode>(fd: &OwnedFd) -> Option<i32> {
    // SAFETY: EVIOCGABS writes a struct input_absinfo.
    unsafe { ioctl(fd, Getter::<OPCODE, AbsInfo>::new()) }.ok().map(|info| info.value)
}

/// What the kernel says a device holds now: the keys down and where its axes are, which are right
/// whatever events this process has read or lost.
struct State {
    keys: Keys,
    /// The left stick's x and y, the d-pad's hat, and the right stick's axes (Device::right_axes).
    stick: [Option<i32>; 2],
    hat: [Option<i32>; 2],
    right: [Option<i32>; 2],
    triggers: [Option<i32>; 2],
}

impl State {
    fn read(device: &Device) -> Option<State> {
        let fd = &device.fd;
        let mut keys: Keys = [0; KEY_BYTES];
        // SAFETY: EVIOCGKEY writes at most the buffer's size.
        unsafe { ioctl(fd, Updater::<EVIOCGKEY, Keys>::new(&mut keys)) }.ok()?;
        let axis = |code| match code {
            ABS_Z => abs_value::<EVIOCGABS_Z>(fd),
            ABS_RX => abs_value::<EVIOCGABS_RX>(fd),
            ABS_RY => abs_value::<EVIOCGABS_RY>(fd),
            ABS_RZ => abs_value::<EVIOCGABS_RZ>(fd),
            ABS_BRAKE => abs_value::<EVIOCGABS_BRAKE>(fd),
            ABS_GAS => abs_value::<EVIOCGABS_GAS>(fd),
            _ => None,
        };
        Some(State {
            keys,
            stick: [abs_value::<EVIOCGABS_X>(fd), abs_value::<EVIOCGABS_Y>(fd)],
            hat: [abs_value::<EVIOCGABS_HAT0X>(fd), abs_value::<EVIOCGABS_HAT0Y>(fd)],
            right: [axis(device.right_axes.0), axis(device.right_axes.1)],
            triggers: device.triggers.map(|t| t.and_then(|t| axis(t.code))),
        })
    }
}

/// Where Input finds a device's State: the kernel's, or a test's.
type Kernel = dyn Fn(&Device) -> Option<State>;

/// struct ff_effect (linux/input.h) with its union as an FF_RUMBLE's: the
/// periodic effect's fields only give the union its size and alignment,
/// which EVIOCSFF's number carries.
#[repr(C)]
struct FfEffect {
    kind: u16,
    id: i16,
    direction: u16,
    trigger: [u16; 2],
    replay: [u16; 2],
    u: FfUnion,
}

#[repr(C)]
union FfUnion {
    /// Strong and weak magnitude.
    rumble: [u16; 2],
    periodic: FfPeriodic,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FfPeriodic {
    waveform: u16,
    period: u16,
    magnitude: i16,
    offset: i16,
    phase: u16,
    envelope: [u16; 4],
    custom_len: u32,
    custom_data: *mut i16,
}

const EVIOCSFF: Opcode = opcode::write::<FfEffect>(b'E', 0x80);

/// A device's name, where it is plugged in and its unique id, as strings
/// the kernel copies into the buffer whose size the number carries.
type Text = [u8; 64];
const EVIOCGNAME: Opcode = opcode::read::<Text>(b'E', 0x06);
const EVIOCGPHYS: Opcode = opcode::read::<Text>(b'E', 0x07);
const EVIOCGUNIQ: Opcode = opcode::read::<Text>(b'E', 0x08);

// EVIOCGID returns struct input_id (bus, vendor, product, version).
type InputId = [u16; 4];
const EVIOCGID: Opcode = opcode::read::<InputId>(b'E', 0x02);

fn playstation_model([_, vendor, product, _]: InputId) -> Option<&'static str> {
    match (vendor, product) {
        (0x054c, 0x05c4 | 0x09cc | 0x0ba0) => Some("DualShock 4"),
        (0x054c, 0x0ce6) => Some("DualSense"),
        (0x054c, 0x0df2) => Some("DualSense Edge"),
        _ => None,
    }
}

fn playstation(fd: &OwnedFd) -> Option<&'static str> {
    let mut id = [0; 4];
    // SAFETY: EVIOCGID writes four native u16 fields.
    unsafe { ioctl(fd, Updater::<EVIOCGID, InputId>::new(&mut id)) }.ok()?;
    playstation_model(id)
}

/// A device's switches: which it has (EVIOCGBIT for EV_SW) and which are on (EVIOCGSW), a bit each.
type Switches = [u8; 8];
const EVIOCGBIT_SW: Opcode = opcode::read::<Switches>(b'E', 0x20 + EV_SW as u8);
const EVIOCGSW: Opcode = opcode::read::<Switches>(b'E', 0x1b);

/// A device's properties (EVIOCGPROP), a bit each: INPUT_PROP_MAX is 0x1f.
type Props = [u8; 4];
const EVIOCGPROP: Opcode = opcode::read::<Props>(b'E', 0x09);
/// What a touchpad (or a pointer of any kind) and a motion sensor say they are.
const INPUT_PROP_POINTER: u16 = 0x00;
const INPUT_PROP_ACCELEROMETER: u16 = 0x06;
/// The keys a device has (EVIOCGBIT for EV_KEY), a bit each.
const EVIOCGBIT_KEY: Opcode = opcode::read::<Keys>(b'E', 0x20 + EV_KEY as u8);

/// Whether a device with absolute axes is a pad: it has a stick's or a pad's buttons, and says it is
/// no touchpad and no motion sensor, whose X and Y are a position and a tilt, not a stick held.
fn gamepad(keys: &Keys, props: &Props) -> bool {
    (BTN_JOYSTICK..=BTN_THUMBR).any(|code| bit(keys, code))
        && !bit(props, INPUT_PROP_POINTER)
        && !bit(props, INPUT_PROP_ACCELEROMETER)
}

/// Whether the device behind an fd is a pad, as far as the kernel says; one that will not say is.
fn is_gamepad(fd: &OwnedFd) -> bool {
    let (mut keys, mut props): (Keys, Props) = ([0; KEY_BYTES], [0; 4]);
    // SAFETY: both write at most the buffer's size.
    if unsafe { ioctl(fd, Updater::<EVIOCGBIT_KEY, Keys>::new(&mut keys)) }.is_err() {
        return true;
    }
    // A kernel without properties has none.
    let _ = unsafe { ioctl(fd, Updater::<EVIOCGPROP, Props>::new(&mut props)) };
    gamepad(&keys, &props)
}

/// A device's sticks: the left one, the right one and the axes it has the right one on.
fn sticks_of(fd: &OwnedFd) -> ([Stick; 2], [Stick; 2], (u16, u16)) {
    let stick = [Stick::of::<EVIOCGABS_X>(fd), Stick::of::<EVIOCGABS_Y>(fd)];
    let (right, right_axes) = match Stick::of::<EVIOCGABS_RX>(fd) {
        rx if rx.range.is_some() => ([rx, Stick::of::<EVIOCGABS_RY>(fd)], (ABS_RX, ABS_RY)),
        _ => ([Stick::of::<EVIOCGABS_Z>(fd), Stick::of::<EVIOCGABS_RZ>(fd)], (ABS_Z, ABS_RZ)),
    };
    (stick, right, right_axes)
}

/// GameCube and Dreamcast read the full travel. Devices without LT/RT keys also
/// generate button presses for the menus and other consoles, including the DS stylus.
#[derive(Clone, Copy)]
struct Trigger {
    code: u16,
    min: i32,
    max: i32,
    button: u16,
    synthesize: bool,
    action: Action,
    at: u8,
}

impl Trigger {
    fn update(&mut self, value: i32, pad: u32) -> bool {
        let travel = i64::from(value.clamp(self.min, self.max)) - i64::from(self.min);
        let range = i64::from(self.max) - i64::from(self.min);
        self.at = ((travel * 255 + range / 2) / range) as u8;
        let threshold = if pad & self.action.bit() != 0 { STICK_RELEASE } else { STICK_PRESS };
        travel as f32 >= threshold * range as f32
    }
}

fn triggers_of(fd: &OwnedFd, right_axes: (u16, u16)) -> [Option<Trigger>; 2] {
    let mut keys = [0; KEY_BYTES];
    // SAFETY: EVIOCGBIT_KEY writes at most the buffer's size.
    let _ = unsafe { ioctl(fd, Updater::<EVIOCGBIT_KEY, Keys>::new(&mut keys)) };
    trigger_axes(&keys, right_axes, |code| match code {
        ABS_BRAKE => Stick::of::<EVIOCGABS_BRAKE>(fd).range,
        ABS_GAS => Stick::of::<EVIOCGABS_GAS>(fd).range,
        ABS_Z => Stick::of::<EVIOCGABS_Z>(fd).range,
        ABS_RZ => Stick::of::<EVIOCGABS_RZ>(fd).range,
        _ => None,
    })
}

fn trigger_axes(
    keys: &Keys,
    right_axes: (u16, u16),
    range: impl Fn(u16) -> Option<(i32, i32)>,
) -> [Option<Trigger>; 2] {
    let axes = [
        (ABS_BRAKE, ABS_Z, BTN_TL2, Action::PrevPage),
        (ABS_GAS, ABS_RZ, BTN_TR2, Action::NextPage),
    ];
    axes.map(|(pedal, z, button, action)| {
        // A pad reporting both a key and an axis must give only one press.
        let synthesize = !bit(keys, button);
        [pedal, z].into_iter().find_map(|code| {
            if code == right_axes.0 || code == right_axes.1 {
                return None;
            }
            let (min, max) = range(code)?;
            Some(Trigger { code, min, max, button, synthesize, action, at: 0 })
        })
    })
}

/// Whether a device's headphone switch is on, if it has one.
fn headphones_in(fd: &OwnedFd) -> Option<bool> {
    let bit = |bits: &Switches| bits[usize::from(SW_HEADPHONE_INSERT / 8)] >> (SW_HEADPHONE_INSERT % 8) & 1 == 1;
    let (mut has, mut on): (Switches, Switches) = ([0; 8], [0; 8]);
    // SAFETY: both write at most the buffer's size.
    unsafe { ioctl(fd, Updater::<EVIOCGBIT_SW, Switches>::new(&mut has)) }.ok()?;
    if !bit(&has) {
        return None;
    }
    // SAFETY: as above.
    unsafe { ioctl(fd, Updater::<EVIOCGSW, Switches>::new(&mut on)) }.ok()?;
    Some(bit(&on))
}

/// One of a device's strings, empty when it has none.
fn text<const OPCODE: Opcode>(fd: &OwnedFd) -> String {
    let mut buf: Text = [0; 64];
    // SAFETY: EVIOCGNAME, EVIOCGPHYS and EVIOCGUNIQ write at most the buffer's size.
    if unsafe { ioctl(fd, Updater::<OPCODE, Text>::new(&mut buf)) }.is_err() {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_owned()
}

/// A stick tilted past this, as a fraction of its travel, presses its
/// direction; back under the second, it lets go.
const STICK_PRESS: f32 = 0.6;
const STICK_RELEASE: f32 = 0.35;

/// One axis of a stick: its range, if the device has it, and the direction
/// it presses (-1, 0 or 1).
#[derive(Clone, Copy, Default)]
struct Stick {
    range: Option<(i32, i32)>,
    pressed: i8,
    /// Where it is, -1 to 1 across its travel.
    at: f32,
}

impl Stick {
    fn of<const OPCODE: Opcode>(fd: &OwnedFd) -> Stick {
        // SAFETY: EVIOCGABS writes a struct input_absinfo.
        let info = unsafe { ioctl(fd, Getter::<OPCODE, AbsInfo>::new()) };
        let range = info.ok().filter(|i| i.maximum > i.minimum).map(|i| (i.minimum, i.maximum));
        Stick { range, pressed: 0, at: 0.0 }
    }
}

struct Device {
    name: String,
    /// What the kernel calls it ("Xbox Wireless Controller"), and its
    /// unique id and where it is plugged in, either may be empty.
    label: String,
    uniq: String,
    phys: String,
    fd: OwnedFd,
    /// Its buttons held, by Action::bit, and the player it plays as (0 to 3).
    pad: u32,
    player: usize,
    /// The buttons that were down when the input came back from someone else (Input::flush): the
    /// press that closed a menu is the menu's, so they are no game's until they are let go.
    masked: u32,
    /// Its events were dropped (SYN_DROPPED): its buttons and axes are taken from the kernel as soon
    /// as what is left of them is read.
    resync: bool,
    /// Its rumble effect once uploaded (Err: it cannot rumble), and whether
    /// it plays.
    rumble: Option<Result<i16, ()>>,
    rumbling: bool,
    /// Its short rumble's effect, once uploaded (Err: it cannot rumble).
    short: Option<Result<i16, ()>>,
    /// Come while the console runs: a short rumble says it is connected.
    greet: bool,
    /// The handheld's own pad (Builtin): always Player 1, its codes following its letters.
    builtin: bool,
    /// hid-playstation reports Square and Triangle by position.
    sony: Option<&'static str>,
    /// The left stick's x and y.
    stick: [Stick; 2],
    /// The right stick's x and y, and the axes it has them on: only where
    /// it is, for a game that reads it (the N64's C buttons).
    right: [Stick; 2],
    right_axes: (u16, u16),
    triggers: [Option<Trigger>; 2],
}

pub struct Input {
    devices: Vec<Device>,
    /// inotify on /dev/input, for devices that appear.
    watch: Option<OwnedFd>,
    /// The direction held down, and when it repeats next.
    held: Option<(Action, Instant)>,
    /// The node of the device that pressed it: the repeat ends with the device.
    held_by: Option<String>,
    actions: Vec<Action>,
    /// The pad each action came from, by its id (None: not a pad's, or a
    /// held direction's repeat).
    by: Vec<Option<String>>,
    /// The pads known, by id, in the order they are players in the menus;
    /// and whether it changed since Input::reordered was asked.
    order: Vec<String>,
    reordered: bool,
    /// In a game: the pad each player's seat is for, by id, while it is
    /// away too (None: the menus', each pad by the order).
    kept: Option<[Option<String>; PLAYERS]>,
    /// The handheld's own pad, on a handheld.
    builtin: Option<Builtin>,
    keys: HandheldKeys,
    /// Whether headphones are in the handheld's jack, as last known, and what to say of it before
    /// the next presses (JackIn or JackOut): a device opening with them in, or a game just over.
    jack: Option<bool>,
    queued: Vec<Action>,
}

/// Menu and the volume keys arrive on different evdev devices. Keep the modifier apart from the
/// repeating key, so several volume presses with Menu held all change brightness.
#[derive(Default)]
struct HandheldKeys {
    menu: bool,
    used: bool,
    volume: [Option<Action>; 2],
}

impl HandheldKeys {
    /// R1 or R2 pressed on the handheld's own pad with its Menu held: fast forward while both are
    /// (Input::fast_forward), held on the pad but no press, and the Menu press then not one.
    fn fast(&mut self, code: u16, value: i32, builtin: bool, pad: &mut u32) -> bool {
        if !(builtin && self.menu && value == 1) {
            return false;
        }
        let bit = match code {
            BTN_TR => Action::NextTab.bit(),
            BTN_TR2 => Action::NextPage.bit(),
            _ => return false,
        };
        self.used = true;
        *pad |= bit;
        true
    }

    /// Whether event() takes a key on a handheld, so it is never one of the pad's buttons.
    fn takes(code: u16, builtin: bool) -> bool {
        (builtin && code == BTN_MODE) || matches!(code, KEY_VOLUMEUP | KEY_VOLUMEDOWN)
    }

    fn event(
        &mut self, code: u16, value: i32, builtin: bool,
        held: &mut Option<(Action, Instant)>, actions: &mut Vec<Action>,
    ) -> bool {
        // L1 with Menu held on the handheld's own pad: a quick save, and the Menu press then not one.
        if builtin && self.menu && code == BTN_TL && value == 1 {
            self.used = true;
            actions.push(Action::QuickSave);
            return true;
        }
        if builtin && code == BTN_MODE {
            match value {
                1 => (self.menu, self.used) = (true, false),
                0 => {
                    if self.menu && !self.used {
                        actions.push(Action::Guide);
                    }
                    self.menu = false;
                }
                _ => {}
            }
            return true;
        }
        let key = match code {
            KEY_VOLUMEUP => 0,
            KEY_VOLUMEDOWN => 1,
            _ => return false,
        };
        match value {
            1 => {
                let action = match (self.menu, key) {
                    (true, 0) => Action::BrightnessUp,
                    (true, _) => Action::BrightnessDown,
                    (false, 0) => Action::VolumeUp,
                    (false, _) => Action::VolumeDown,
                };
                self.used |= self.menu;
                self.volume[key] = Some(action);
                actions.push(action);
                *held = Some((action, Instant::now() + REPEAT_DELAY));
            }
            0 => {
                if let Some(action) = self.volume[key].take()
                    && held.is_some_and(|(a, _)| a == action)
                {
                    *held = None;
                }
            }
            _ => {}
        }
        true
    }
}

/// The players a game can have.
pub const PLAYERS: usize = 4;

/// The handheld's own pad's id, as Input::seats and /data/pads give it.
pub const BUILTIN: &str = "builtin";

/// The handheld's own pad (docs/ui.md): its input device by a part of its name (any case), and its
/// codes swapped so they follow its letters (A and B, X and Y), where its driver gives them in the
/// Xbox pad's places.
#[derive(Clone, Debug, PartialEq)]
pub struct Builtin {
    pub name: String,
    pub swap_ab: bool,
    pub swap_xy: bool,
}

/// A player's pad as Input::seats gives it: its id and what the kernel
/// calls it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seat<'a> {
    pub id: &'a str,
    pub label: &'a str,
}

impl Device {
    /// Its id: the Bluetooth address, else where it is plugged in, else its
    /// node, which a device that comes back may not have again.
    fn id(&self) -> &str {
        if self.builtin {
            return BUILTIN;
        }
        [&self.uniq, &self.phys, &self.name].into_iter().find(|s| !s.is_empty()).map_or("", |s| s.as_str())
    }

    /// A pad, a player of its own: a device with a stick and a pad's buttons (not the TV's remote,
    /// a keyboard, a touchpad or a motion sensor: those have no stick, whatever axes they report).
    fn is_pad(&self) -> bool {
        self.stick[0].range.is_some()
    }

    fn swaps(&self, builtin: Option<&Builtin>) -> (bool, bool) {
        if let Some(b) = builtin.filter(|_| self.builtin) {
            return (b.swap_ab, b.swap_xy);
        }
        // Square is BTN_WEST (BTN_Y), triangle BTN_NORTH (BTN_X).
        (false, self.sony.is_some())
    }

    /// A short rumble, its effect uploaded the first time and kept.
    fn buzz(&mut self) {
        let id = *self.short.get_or_insert_with(|| {
            let mut effect = FfEffect {
                kind: FF_RUMBLE,
                id: -1,
                direction: 0,
                trigger: [0; 2],
                replay: [300, 0],
                u: FfUnion { rumble: [0xffff, 0x8000] },
            };
            // SAFETY: EVIOCSFF reads a struct ff_effect and writes its id back.
            unsafe { ioctl(&self.fd, Updater::<EVIOCSFF, FfEffect>::new(&mut effect)) }.map(|()| effect.id).map_err(|_| ())
        });
        if let Ok(id) = id {
            play(&self.fd, id, true);
        }
    }

    /// The directions its stick holds, by Action::bit.
    fn stick_directions(&self) -> u32 {
        use Action::*;
        let held = |s: &Stick, back: Action, on: Action| match s.pressed {
            -1 => back.bit(),
            1 => on.bit(),
            _ => 0,
        };
        held(&self.stick[0], Left, Right) | held(&self.stick[1], Up, Down)
    }

    /// Takes its buttons and axes from the kernel's State, if it can be had. Whether it could.
    fn sync(&mut self, kernel: &Kernel, swap: (bool, bool), handheld: bool) -> bool {
        let Some(now) = kernel(self) else {
            return false;
        };
        self.restore(&now, swap, handheld);
        true
    }

    /// Its buttons and axes as State has them, as read() would have left them had it seen every
    /// event since the device came. Only those: what the menus act on is not touched, so no action
    /// comes of a button found down, and no direction repeats. `swap` and `handheld` are read()'s.
    fn restore(&mut self, now: &State, swap: (bool, bool), handheld: bool) {
        let (mut held, mut actions, mut pad) = (None, Vec::new(), 0);
        self.stick = self.stick.map(|s| Stick { pressed: 0, at: 0.0, ..s });
        // The hat first: at rest, even one the device does not have, it lets go of the directions the
        // stick and the keys down then press.
        for (code, value) in [(ABS_HAT0X, now.hat[0]), (ABS_HAT0Y, now.hat[1]), (ABS_X, now.stick[0]), (ABS_Y, now.stick[1])] {
            if let Some(value) = value {
                event(EV_ABS, code, value, &mut self.stick, &mut held, &mut actions, &mut pad);
            }
        }
        for code in (0..=KEY_MAX as u16).filter(|&code| bit(&now.keys, code)) {
            // The handheld's keys are HandheldKeys', never the pad's.
            if handheld && HandheldKeys::takes(code, self.builtin) {
                continue;
            }
            event(EV_KEY, letters(code, swap), 1, &mut self.stick, &mut held, &mut actions, &mut pad);
        }
        for (axis, value) in self.right.iter_mut().zip(now.right) {
            axis.at = match (axis.range, value) {
                (Some((min, max)), Some(value)) => 2.0 * (value - min) as f32 / (max - min) as f32 - 1.0,
                _ => 0.0,
            };
        }
        for (trigger, value) in self.triggers.iter_mut().zip(now.triggers) {
            if let Some(t) = trigger {
                let down = t.update(value.unwrap_or(t.min), self.pad);
                if down && t.synthesize {
                    pad |= t.action.bit();
                }
            }
        }
        self.pad = pad;
        self.masked &= pad;
    }
}

/// Whether a bit is set in what an EVIOCG* ioctl wrote.
fn bit(bits: &[u8], n: u16) -> bool {
    bits.get(usize::from(n / 8)).is_some_and(|b| b >> (n % 8) & 1 == 1)
}

impl Input {
    pub fn open() -> Input {
        let watch = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC)
            .and_then(|fd| inotify::add_watch(&fd, DIR, inotify::WatchFlags::CREATE).map(|_| fd))
            .inspect_err(|e| eprintln!("solui: cannot watch {DIR}: {e}"))
            .ok();
        let mut input = Input::with(watch);
        let mut names: Vec<String> = std::fs::read_dir(DIR)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.starts_with("event"))
            .collect();
        names.sort();
        for name in names {
            input.add(name, false);
        }
        input
    }

    fn with(watch: Option<OwnedFd>) -> Input {
        Input {
            devices: Vec::new(),
            watch,
            held: None,
            held_by: None,
            actions: Vec::with_capacity(16),
            by: Vec::with_capacity(16),
            order: Vec::new(),
            reordered: false,
            kept: None,
            builtin: None,
            keys: HandheldKeys::default(),
            jack: None,
            queued: Vec::new(),
        }
    }

    /// On a handheld: its own pad, by its device's name, Player 1 from now on.
    pub fn use_builtin(&mut self, builtin: Builtin) {
        self.builtin = Some(builtin);
        for d in &mut self.devices {
            // The handheld's own pad is a pad by its name, whatever buttons it says it has.
            if !d.is_pad() && is_builtin(self.builtin.as_ref(), &d.label) {
                (d.stick, d.right, d.right_axes) = sticks_of(&d.fd);
                d.triggers = triggers_of(&d.fd, d.right_axes);
                self.reordered |= d.is_pad();
            }
            let own = d.is_pad() && is_builtin(self.builtin.as_ref(), &d.label);
            // Known by its node or place before: by its own id from now on.
            if own && !d.builtin {
                let was = d.id().to_owned();
                self.order.retain(|id| *id != was);
            }
            d.builtin = own;
        }
        if self.devices.iter().any(|d| d.builtin) {
            self.order.retain(|id| id != BUILTIN);
            self.order.insert(0, BUILTIN.to_owned());
        }
        self.seat_all();
    }

    /// Whether the handheld's own pad is here.
    pub fn has_builtin(&self) -> bool {
        self.devices.iter().any(|d| d.builtin)
    }

    /// The player the handheld's own pad plays as: whose motor is the handheld's.
    pub fn builtin_player(&self) -> Option<usize> {
        self.devices.iter().find(|d| d.builtin).map(|d| d.player)
    }

    fn add(&mut self, name: String, greet: bool) {
        self.add_in(DIR, name, greet);
    }

    /// Opens the device whose node `name` is in `dir`, unless it is open already: a node can be named
    /// twice (by the listing and the watch that began before it, or by two creates inotify did not merge
    /// because another node came between), and a second entry for it would act on every press twice
    /// and sit down as a second player.
    fn add_in(&mut self, dir: &str, name: String, greet: bool) {
        if self.devices.iter().any(|d| d.name == name) {
            // The one open may be a device that went and whose node a new one took: reading lets it
            // go, and the new one is then opened below.
            self.read();
            if self.devices.iter().any(|d| d.name == name) {
                return;
            }
        }
        let path = format!("{dir}/{name}");
        // Written to as well, to rumble: else read only.
        let flags = OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = rustix::fs::open(&path, OFlags::RDWR | flags, Mode::empty())
            .or_else(|_| rustix::fs::open(&path, OFlags::RDONLY | flags, Mode::empty()));
        match fd {
            Ok(fd) => {
                let (mut stick, mut right, right_axes) = sticks_of(&fd);
                let (label, phys) = (text::<EVIOCGNAME>(&fd), text::<EVIOCGPHYS>(&fd));
                if let Some(on) = headphones_in(&fd) {
                    self.jack = Some(on);
                    self.queued.push(if on { Action::JackIn } else { Action::JackOut });
                }
                let uniq = text::<EVIOCGUNIQ>(&fd).to_lowercase();
                let (pad, player, masked, resync, rumble, rumbling, short) = (0, 0, 0, false, None, false, None);
                let builtin = stick[0].range.is_some() && is_builtin(self.builtin.as_ref(), &label);
                // A touchpad's or a motion sensor's axes are no stick (the handheld's own pad is one by its
                // name; use_builtin gives it its axes back should it be known only after).
                if stick[0].range.is_some() && !builtin && !is_gamepad(&fd) {
                    eprintln!("solui: {path} ({label}) has axes but no pad's buttons: not a pad");
                    (stick, right) = Default::default();
                }
                let sony = playstation(&fd);
                // The touchpad and motion sensors have the same VID/PID.
                // Don't poll those event streams or count them as players.
                if sony.is_some() && stick[0].range.is_none() {
                    return;
                }
                let triggers = if stick[0].range.is_some() { triggers_of(&fd, right_axes) } else { [None; 2] };
                let device = Device {
                    sony, name, label, uniq, phys, fd, pad, player, masked, resync, rumble, rumbling, short, greet, builtin, stick, right,
                    right_axes, triggers,
                };
                self.place(device)
            }
            Err(e) => eprintln!("solui: cannot open {path}: {e}"),
        }
    }

    /// Takes a device in; a pad new to the console goes last in its order.
    fn place(&mut self, device: Device) {
        if device.is_pad() && !self.order.iter().any(|id| id == device.id()) {
            // The handheld's own pad is Player 1, whatever came before it.
            if device.builtin {
                self.order.insert(0, BUILTIN.to_owned());
            } else {
                self.order.push(device.id().to_owned());
            }
            self.reordered = true;
        }
        self.devices.push(device);
        self.seat_all();
    }

    /// Gives every device its player. In the menus the pads connected are
    /// players 1 to N by the order; in a game a pad sits in its own seat
    /// while it is free, and one without takes the first seat no pad sits
    /// in, which is then its. Past four pads, the rest play as the fourth. A
    /// device that is not a pad plays as the pad it is part of (the same
    /// Bluetooth address), else as the first.
    fn seat_all(&mut self) {
        let Input { devices, order, kept, .. } = self;
        let mut pads: Vec<usize> = (0..devices.len()).filter(|&i| devices[i].is_pad()).collect();
        let mut taken = [false; PLAYERS];
        match kept {
            None => {
                let rank = |i: &usize| order.iter().position(|id| id == devices[*i].id()).unwrap_or(usize::MAX);
                pads.sort_by_key(rank);
                for (n, &i) in pads.iter().enumerate() {
                    devices[i].player = n.min(PLAYERS - 1);
                }
            }
            Some(seats) => {
                let mut unseated = Vec::new();
                for &i in &pads {
                    let own = seats.iter().position(|s| s.as_deref() == Some(devices[i].id()));
                    match own.filter(|&p| !taken[p]) {
                        Some(p) => (devices[i].player, taken[p]) = (p, true),
                        None => unseated.push(i),
                    }
                }
                for i in unseated {
                    let p = (0..PLAYERS).find(|&p| !taken[p]).unwrap_or(PLAYERS - 1);
                    (devices[i].player, taken[p]) = (p, true);
                    for seat in seats.iter_mut().filter(|s| s.as_deref() == Some(devices[i].id())) {
                        *seat = None;
                    }
                    seats[p] = Some(devices[i].id().to_owned());
                }
            }
        }
        for i in 0..devices.len() {
            if devices[i].is_pad() {
                continue;
            }
            let uniq = &devices[i].uniq;
            let pad = devices.iter().find(|d| d.is_pad() && !uniq.is_empty() && d.uniq == *uniq);
            let player = pad.map_or(0, |d| d.player);
            devices[i].player = player;
        }
    }

    /// The pads known before, by id, in order (from /data/pads): the menus
    /// seat the pads by it, those not in it after.
    pub fn prefer(&mut self, order: Vec<String>) {
        let rest: Vec<String> = self.order.drain(..).filter(|id| !order.contains(id)).collect();
        self.order = order;
        self.order.extend(rest);
        self.seat_all();
    }

    /// The pads known, in order, to keep for the next start; with whether
    /// it changed since asked last.
    pub fn order(&self) -> &[String] {
        &self.order
    }

    pub fn reordered(&mut self) -> bool {
        std::mem::take(&mut self.reordered)
    }

    /// From now on as in a game: each pad keeps the player it is now.
    pub fn keep(&mut self) {
        let mut seats: [Option<String>; PLAYERS] = Default::default();
        for d in self.devices.iter().filter(|d| d.is_pad()) {
            seats[d.player].get_or_insert_with(|| d.id().to_owned());
        }
        self.kept = Some(seats);
    }

    /// Who plays as whom, by id, the first player's first (empty: no one);
    /// pads not named take the seats left. In the menus it is the order, the
    /// pads named first.
    pub fn seat(&mut self, ids: &[String]) {
        match &mut self.kept {
            Some(seats) => {
                *seats = Default::default();
                for (seat, id) in seats.iter_mut().zip(ids).filter(|(_, id)| !id.is_empty()) {
                    *seat = Some(id.clone());
                }
            }
            None => {
                let named: Vec<String> = ids.iter().filter(|id| !id.is_empty()).cloned().collect();
                self.reordered |= !self.order.starts_with(&named);
                let rest: Vec<String> = self.order.drain(..).filter(|id| !named.contains(id)).collect();
                self.order = named;
                self.order.extend(rest);
            }
        }
        self.seat_all();
    }

    /// How many players a game plugs in: up to the last seat a pad sits in,
    /// in a game also one waiting for its pad, so a controller stays in its
    /// port while the pad drops and comes back.
    pub fn seated(&self) -> usize {
        let sitting = self.devices.iter().filter(|d| d.is_pad()).map(|d| d.player + 1).max().unwrap_or(0);
        let waiting = self.kept.as_ref().and_then(|seats| seats.iter().rposition(Option::is_some)).map_or(0, |p| p + 1);
        sitting.max(waiting)
    }

    /// Each player's pad, the first if several play as one.
    pub fn seats(&self) -> [Option<Seat<'_>>; PLAYERS] {
        let mut seats = [None; PLAYERS];
        for d in self.devices.iter().filter(|d| d.is_pad()) {
            seats[d.player].get_or_insert(Seat { id: d.id(), label: d.sony.unwrap_or(&d.label) });
        }
        seats
    }

    /// The pad each action the last wait gave came from, by id, as the
    /// actions go (None: not a pad's).
    pub fn pressed_by(&self) -> &[Option<String>] {
        &self.by
    }

    /// Waits until input comes or `timeout` passes (None: no limit, Some(0):
    /// not at all), then returns the actions that came, with any repeats of
    /// a held direction that fell due.
    pub fn wait(&mut self, timeout: Option<Duration>) -> &[Action] {
        self.actions.clear();
        self.by.clear();
        // What the jack said while nobody read the presses: at once, with no waiting.
        for a in self.queued.drain(..) {
            self.actions.push(a);
            self.by.push(None);
        }
        let timeout = if self.actions.is_empty() { timeout } else { Some(Duration::ZERO) };
        // Never past the next repeat.
        let timeout = match self.held {
            Some((_, at)) => {
                let until = at.saturating_duration_since(Instant::now());
                Some(timeout.map_or(until, |t| t.min(until)))
            }
            None => timeout,
        };
        if timeout != Some(Duration::ZERO) {
            let mut fds: Vec<PollFd> = self.devices.iter().map(|d| PollFd::new(&d.fd, PollFlags::IN)).collect();
            fds.extend(self.watch.as_ref().map(|fd| PollFd::new(fd, PollFlags::IN)));
            let timeout = timeout.map(|t| Timespec { tv_sec: t.as_secs() as _, tv_nsec: t.subsec_nanos() as _ });
            if let Err(e) = poll(&mut fds, timeout.as_ref())
                && e != Errno::INTR
            {
                eprintln!("solui: poll: {e}");
            }
        }
        // A pad gone before one come, so the order of the two is the same
        // in solui and the game host, whenever either looks.
        self.read();
        self.hotplug();
        self.note_jack();
        if let Some((action, at)) = self.held
            && Instant::now() >= at
        {
            self.actions.push(action);
            self.by.push(None);
            // Held long enough, the Xbox button means sleep, once; the power button, its menu.
            let once = matches!(action, Action::GuideHold | Action::PowerHold);
            self.held = if once { None } else { Some((action, at + REPEAT_EVERY)) };
        }
        &self.actions
    }

    /// The buttons held now on any device, by Action::bit.
    pub fn pad(&self) -> u32 {
        self.devices.iter().fold(0, |b, d| b | d.pad)
    }

    /// Each player's buttons held now, by Action::bit: what a game reads each
    /// frame.
    pub fn players(&self) -> [u32; PLAYERS] {
        let mut players = [0; PLAYERS];
        for d in &self.devices {
            players[d.player] |= self.for_game(d);
        }
        players
    }

    /// A device's buttons as the game gets them: none while its Xbox button is held (the handheld's
    /// Menu on its own pad), which opens the menu, sleeps or speeds the game up, none of them play;
    /// so RB in fast forward's chord is not the game's. Nor are the ones held since before the game
    /// had the input back (Device::masked).
    fn for_game(&self, d: &Device) -> u32 {
        if d.pad & Action::Guide.bit() != 0 || (d.builtin && self.keys.menu) { 0 } else { d.pad & !d.masked }
    }

    /// Fast forward held, the game host's: the Xbox button with RB or RT on one pad, or the
    /// handheld's Menu with R1 or R2 on its own; as long as both are.
    pub fn fast_forward(&self) -> bool {
        let shoulder = Action::NextTab.bit() | Action::NextPage.bit();
        self.devices.iter().any(|d| d.pad & shoulder != 0 && (d.pad & Action::Guide.bit() != 0 || (d.builtin && self.keys.menu)))
    }

    /// As players(), but for the directions a stick holds: for a core whose
    /// d-pad is the pad's own.
    pub fn player_buttons(&self) -> [u32; PLAYERS] {
        let mut players = [0; PLAYERS];
        for d in &self.devices {
            players[d.player] |= self.for_game(d) & !d.stick_directions();
        }
        players
    }

    /// Rumbles each player's pads, or stops them, as the game's motors run:
    /// a pad's rumble effect is uploaded the first time, and one that cannot
    /// rumble is left be. The effects go when the devices are closed.
    pub fn rumble(&mut self, motors: [bool; PLAYERS]) {
        for d in self.devices.iter_mut().filter(|d| d.is_pad()) {
            let on = motors[d.player];
            if on == d.rumbling {
                continue;
            }
            d.rumbling = on;
            let id = *d.rumble.get_or_insert_with(|| {
                // Strong and weak motors at three quarters, as long as it is not stopped.
                let mut effect = FfEffect {
                    kind: FF_RUMBLE,
                    id: -1,
                    direction: 0,
                    trigger: [0; 2],
                    replay: [0; 2],
                    u: FfUnion { rumble: [0xc000, 0xc000] },
                };
                // SAFETY: EVIOCSFF reads a struct ff_effect and writes its id back.
                unsafe { ioctl(&d.fd, Updater::<EVIOCSFF, FfEffect>::new(&mut effect)) }
                    .map(|()| effect.id)
                    .map_err(|e| eprintln!("solui: {} cannot rumble: {e}", d.name))
            });
            let Ok(id) = id else { continue };
            play(&d.fd, id, on);
        }
    }

    /// A pad just connected rumbles for a moment, its own effect apart from
    /// a game's, whatever the settings say (Pady i gracze › Wibracje).
    pub fn greet(&mut self) {
        for d in self.devices.iter_mut().filter(|d| d.greet) {
            d.greet = false;
            if d.is_pad() {
                d.buzz();
            }
        }
    }

    /// The pads with this id rumble for a moment, as one connecting does:
    /// a pad taking its number in Ustaw graczy.
    pub fn buzz(&mut self, id: &str) {
        for d in self.devices.iter_mut().filter(|d| d.is_pad() && d.id() == id) {
            d.buzz();
        }
    }

    /// How many pads there are, a player each.
    pub fn pads(&self) -> usize {
        self.devices.iter().filter(|d| d.is_pad()).count()
    }

    /// Each player's left stick, -1 to 1 each way (right and down
    /// positive), held furthest from the centre: for a core that takes the
    /// stick as a stick (the N64's).
    pub fn sticks(&self) -> [(f32, f32); PLAYERS] {
        self.furthest(|d| (d.stick[0].at, d.stick[1].at))
    }

    /// Each player's right stick, as sticks() the left: for the N64's C
    /// buttons.
    pub fn right_sticks(&self) -> [(f32, f32); PLAYERS] {
        self.furthest(|d| (d.right[0].at, d.right[1].at))
    }

    /// LT and RT for each player, from released to fully pressed. A pad
    /// with keys only reports 0 or 255. A pad with both gives its axes.
    pub fn triggers(&self) -> [(u8, u8); PLAYERS] {
        let mut triggers = [(0u8, 0u8); PLAYERS];
        for d in &self.devices {
            if d.pad & Action::Guide.bit() != 0 || (d.builtin && self.keys.menu) {
                continue;
            }
            let travel = |index: usize, action: Action| {
                if d.masked & action.bit() != 0 {
                    0
                } else if let Some(t) = d.triggers[index] {
                    t.at
                } else if d.pad & action.bit() != 0 {
                    255
                } else {
                    0
                }
            };
            let (lt, rt) = &mut triggers[d.player];
            *lt = (*lt).max(travel(0, Action::PrevPage));
            *rt = (*rt).max(travel(1, Action::NextPage));
        }
        triggers
    }

    fn furthest(&self, at: impl Fn(&Device) -> (f32, f32)) -> [(f32, f32); PLAYERS] {
        let far = |s: &(f32, f32)| s.0.hypot(s.1);
        let mut sticks = [(0.0, 0.0); PLAYERS];
        for d in &self.devices {
            let s = at(d);
            if far(&s) > far(&sticks[d.player]) {
                sticks[d.player] = s;
            }
        }
        sticks
    }

    /// The jack as the actions just read leave it.
    fn note_jack(&mut self) {
        if let Some(&a) = self.actions.iter().rev().find(|a| matches!(a, Action::JackIn | Action::JackOut)) {
            self.jack = Some(a == Action::JackIn);
        }
    }

    /// Forgets what came while someone else had the buttons (a game): the presses waiting are read
    /// and dropped, nothing is held. The buttons are then as the kernel has them now, not as the
    /// events read left them (some are behind a press whose release has not come yet, some lost
    /// theirs), and the ones down stay out of the game's until they are let go: the press that chose
    /// Resume in solui's menu was not the game's.
    pub fn flush(&mut self) {
        self.flush_with(&State::read);
    }

    fn flush_with(&mut self, kernel: &Kernel) {
        self.read_with(kernel);
        self.hotplug();
        self.note_jack();
        self.actions.clear();
        self.by.clear();
        // The jack as it is now: it may have changed while the game had the input.
        self.queued.retain(|a| !matches!(a, Action::JackIn | Action::JackOut));
        if let Some(on) = self.jack {
            self.queued.push(if on { Action::JackIn } else { Action::JackOut });
        }
        (self.held, self.held_by) = (None, None);
        self.keys = HandheldKeys::default();
        let handheld = self.builtin.is_some();
        for d in &mut self.devices {
            let swap = d.swaps(self.builtin.as_ref());
            // Without the kernel's word the books stand, and what they hold is masked all the same.
            d.sync(kernel, swap, handheld);
            d.masked = d.pad;
        }
    }

    fn hotplug(&mut self) {
        let Some(watch) = &self.watch else {
            return;
        };
        let mut buf = [MaybeUninit::uninit(); 1024];
        let mut reader = inotify::Reader::new(watch, &mut buf);
        let mut added = Vec::new();
        while let Ok(event) = reader.next() {
            if let Some(name) = event.file_name().and_then(|n| n.to_str().ok())
                && name.starts_with("event")
                && !added.iter().any(|n| n == name)
            {
                added.push(name.to_owned());
            }
        }
        for name in added {
            self.add(name, true);
        }
    }

    fn read(&mut self) {
        self.read_with(&State::read);
    }

    fn read_with(&mut self, kernel: &Kernel) {
        let Input { devices, held, held_by, actions, by, builtin, keys, .. } = self;
        let handheld = builtin.is_some();
        let mut buf = [0u8; EVENT_SIZE * 64];
        let before = devices.len();
        let mut synced = false;
        // A device that goes takes its buttons with it, and frees its player.
        devices.retain_mut(|device| loop {
            let id = device.is_pad().then(|| device.id().to_owned());
            let swap = device.swaps(builtin.as_ref());
            let Device { name, fd, pad, masked, resync, stick, right, right_axes, triggers, builtin: own, .. } = device;
            // A device that is an input device does not read empty (it fails with ENODEV when it goes).
            let read = match rustix::io::read(&*fd, &mut buf) {
                Ok(0) => Err(Errno::NODEV),
                read => read,
            };
            match read {
                Ok(n) => {
                    let held_was = *held;
                    for e in buf[..n].chunks_exact(EVENT_SIZE) {
                        let kind = u16::from_ne_bytes([e[2 * LONG], e[2 * LONG + 1]]);
                        let code = letters(u16::from_ne_bytes([e[2 * LONG + 2], e[2 * LONG + 3]]), swap);
                        let value = i32::from_ne_bytes([e[2 * LONG + 4], e[2 * LONG + 5], e[2 * LONG + 6], e[2 * LONG + 7]]);
                        'event: {
                            // The kernel dropped events this device had for us: what the rest of them say
                            // may not be so, and the state is taken from the kernel when they are read.
                            if kind == EV_SYN && code == SYN_DROPPED {
                                *resync = true;
                                break 'event;
                            }
                            // Send only threshold crossings through the usual key handling,
                            // including fast forward, masking on resume and menu navigation.
                            let (kind, code, value) = if kind == EV_ABS
                                && let Some(t) = triggers.iter_mut().flatten().find(|t| t.code == code)
                            {
                                let down = t.update(value, *pad);
                                if !t.synthesize || down == (*pad & t.action.bit() != 0) {
                                    break 'event;
                                }
                                (EV_KEY, t.button, i32::from(down))
                            } else {
                                (kind, code, value)
                            };
                            if builtin.is_some() && kind == EV_KEY
                                && (keys.fast(code, value, *own, pad) || keys.event(code, value, *own, held, actions))
                            {
                                break 'event;
                            }
                            // The right stick only moves: no press of a direction.
                            if kind == EV_ABS && (code == right_axes.0 || code == right_axes.1) {
                                let axis = &mut right[usize::from(code == right_axes.1)];
                                if let Some((min, max)) = axis.range {
                                    axis.at = 2.0 * (value - min) as f32 / (max - min) as f32 - 1.0;
                                }
                                break 'event;
                            }
                            event(kind, code, value, stick, held, actions, pad);
                        }
                        // A button let go is the game's again at its next press.
                        *masked &= *pad;
                    }
                    // The actions this device gave, said as its.
                    by.resize(actions.len(), id);
                    if *held != held_was {
                        *held_by = held.map(|_| name.clone());
                    }
                }
                Err(Errno::AGAIN) => {
                    if std::mem::take(resync) {
                        synced |= device.sync(kernel, swap, handheld);
                    }
                    return true;
                }
                Err(Errno::INTR) => {}
                Err(e) => {
                    eprintln!("solui: {name} is gone: {e}");
                    // What it held down is not held any more: nothing would end its repeat.
                    if held_by.as_deref() == Some(name.as_str()) {
                        (*held, *held_by) = (None, None);
                    }
                    return false;
                }
            }
        });
        // A direction whose release was among the lost events would repeat for good, the Xbox or the
        // power button would mean sleep or its menu for no one holding it.
        if synced
            && let Some((action, _)) = *held
            && let Some(button) = match action {
                Action::Left | Action::Right | Action::Up | Action::Down => Some(action),
                Action::GuideHold => Some(Action::Guide),
                Action::PowerHold => Some(Action::Power),
                _ => None,
            }
            && !devices.iter().any(|d| d.pad & button.bit() != 0)
        {
            *held = None;
        }
        // In the menus the pads after one gone move up a player.
        if devices.len() != before {
            self.seat_all();
        }
    }
}

/// Whether a device is the handheld's own pad, by its name.
fn is_builtin(builtin: Option<&Builtin>, label: &str) -> bool {
    builtin.is_some_and(|b| !b.name.is_empty() && label.to_lowercase().contains(&b.name.to_lowercase()))
}

/// A code as its button's letter means it (Builtin): A and B, X and Y swapped where asked.
fn letters(code: u16, (ab, xy): (bool, bool)) -> u16 {
    match code {
        BTN_SOUTH if ab => BTN_EAST,
        BTN_EAST if ab => BTN_SOUTH,
        BTN_X if xy => BTN_Y,
        BTN_Y if xy => BTN_X,
        _ => code,
    }
}

/// Plays an uploaded force feedback effect, or stops it: an EV_FF event.
fn play(fd: &OwnedFd, id: i16, on: bool) {
    let mut event = [0u8; EVENT_SIZE];
    event[2 * LONG..2 * LONG + 2].copy_from_slice(&EV_FF.to_ne_bytes());
    event[2 * LONG + 2..2 * LONG + 4].copy_from_slice(&(id as u16).to_ne_bytes());
    event[2 * LONG + 4..].copy_from_slice(&i32::from(on).to_ne_bytes());
    if let Err(e) = rustix::io::write(fd, &event) {
        eprintln!("solui: rumble: {e}");
    }
}

/// One evdev event: a press of a button or key (value 1; 0 is a release,
/// 2 the kernel's repeat), a d-pad that reports as a hat axis, or the left
/// stick.
fn event(
    kind: u16,
    code: u16,
    value: i32,
    stick: &mut [Stick; 2],
    held: &mut Option<(Action, Instant)>,
    actions: &mut Vec<Action>,
    pad: &mut u32,
) {
    use Action::*;
    // A centred hat lets go of both directions of its axis.
    if kind == EV_ABS && value == 0 {
        match code {
            ABS_HAT0X => *pad &= !(Left.bit() | Right.bit()),
            ABS_HAT0Y => *pad &= !(Up.bit() | Down.bit()),
            _ => {}
        }
    }
    let (action, pressed) = match (kind, code, value) {
        (EV_ABS, ABS_X | ABS_Y, _) => {
            let axis = &mut stick[usize::from(code == ABS_Y)];
            let Some((min, max)) = axis.range else {
                return;
            };
            // -1 to 1 across the stick's travel.
            let at = 2.0 * (value - min) as f32 / (max - min) as f32 - 1.0;
            axis.at = at;
            let pressed = match axis.pressed {
                0 if at.abs() > STICK_PRESS => at.signum() as i8,
                p if p != 0 && at * f32::from(p) < STICK_RELEASE => 0,
                p => p,
            };
            if pressed == axis.pressed {
                return;
            }
            let direction = |p: i8| match (code, p) {
                (ABS_X, -1) => Left,
                (ABS_X, _) => Right,
                (_, -1) => Up,
                _ => Down,
            };
            let change = if pressed != 0 { (direction(pressed), true) } else { (direction(axis.pressed), false) };
            axis.pressed = pressed;
            change
        }
        (EV_ABS, ABS_HAT0X, -1) => (Left, true),
        (EV_ABS, ABS_HAT0X, 1) => (Right, true),
        (EV_ABS, ABS_HAT0Y, -1) => (Up, true),
        (EV_ABS, ABS_HAT0Y, 1) => (Down, true),
        // A centred hat lets go of its axis' direction.
        (EV_ABS, ABS_HAT0X, 0) => (if held.is_some_and(|(a, _)| a == Left) { Left } else { Right }, false),
        (EV_ABS, ABS_HAT0Y, 0) => (if held.is_some_and(|(a, _)| a == Up) { Up } else { Down }, false),
        // The handheld's headphone jack: said as it changes, never held.
        (EV_SW, SW_HEADPHONE_INSERT, on) => {
            actions.push(if on != 0 { JackIn } else { JackOut });
            return;
        }
        (EV_KEY, _, 0 | 1) => {
            let action = match code {
                KEY_LEFT | BTN_DPAD_LEFT => Left,
                KEY_RIGHT | BTN_DPAD_RIGHT => Right,
                KEY_UP | BTN_DPAD_UP => Up,
                KEY_DOWN | BTN_DPAD_DOWN => Down,
                KEY_ENTER | KEY_OK | KEY_SELECT | KEY_GREEN | BTN_SOUTH => Accept,
                KEY_ESC | KEY_BACKSPACE | KEY_BACK | KEY_EXIT | KEY_RED | BTN_EAST => Back,
                // Page up and down are the bumpers, as sol-input sends them.
                KEY_Q | KEY_PAGEUP | KEY_CHANNELDOWN | BTN_TL => PrevTab,
                KEY_E | KEY_PAGEDOWN | KEY_CHANNELUP | BTN_TR => NextTab,
                KEY_X | KEY_BLUE | BTN_X => X,
                KEY_Y | KEY_YELLOW | BTN_Y => Y,
                KEY_1 | KEY_REWIND | BTN_TL2 => PrevPage,
                KEY_3 | KEY_FASTFORWARD | BTN_TR2 => NextPage,
                KEY_M | KEY_MENU | KEY_CONTEXT_MENU | KEY_INFO | BTN_START => Menu,
                KEY_PLAYPAUSE | KEY_PLAYCD | KEY_PAUSECD => Menu,
                KEY_V | BTN_SELECT => View,
                KEY_H | KEY_ROOT_MENU | KEY_SETUP | KEY_MEDIA_TOP_MENU | BTN_MODE => Guide,
                KEY_VOLUMEUP => VolumeUp,
                KEY_VOLUMEDOWN => VolumeDown,
                KEY_POWER => Power,
                _ => return,
            };
            (action, value == 1)
        }
        _ => return,
    };
    if pressed {
        *pad |= action.bit();
    } else {
        *pad &= !action.bit();
    }
    // The Xbox button with LB, either first: a quick save, once a press (the game host's). It is no
    // press of LB, and the Xbox button opens no menu as it goes and does not mean sleep.
    if pressed && matches!(action, Guide | PrevTab) && *pad & Guide.bit() != 0 && *pad & PrevTab.bit() != 0 {
        if held.is_some_and(|(a, _)| a == GuideHold) {
            *held = None;
        }
        actions.push(QuickSave);
        return;
    }
    // The Xbox button with RB or RT, either first: fast forward while both are held
    // (Input::fast_forward). It is no press of either, and the Xbox button opens no menu as it goes
    // and does not mean sleep.
    let shoulder = NextTab.bit() | NextPage.bit();
    if pressed && *pad & Guide.bit() != 0 && *pad & shoulder != 0 {
        if held.is_some_and(|(a, _)| a == GuideHold) {
            *held = None;
        }
        return;
    }
    // The Xbox button is Guide as it is let go, unless held into GuideHold (wait); the handheld's
    // power button the same, into PowerHold.
    if let Some((hold, after)) = match action {
        Guide => Some((GuideHold, HOLD)),
        Power => Some((PowerHold, POWER_HOLD)),
        _ => None,
    } {
        if pressed {
            *held = Some((hold, Instant::now() + after));
        } else if held.is_some_and(|(a, _)| a == hold) {
            *held = None;
            actions.push(action);
        }
        return;
    }
    // The volume and brightness keys repeat while held, as the directions do.
    let direction = matches!(action, Left | Right | Up | Down | VolumeUp | VolumeDown | BrightnessUp | BrightnessDown);
    if pressed {
        actions.push(action);
        if direction {
            *held = Some((action, Instant::now() + REPEAT_DELAY));
        }
    } else if held.is_some_and(|(a, _)| a == action) {
        *held = None;
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    use super::*;

    /// Feeds events to one device; returns the actions and what is held.
    fn feed(events: &[(u16, u16, i32)]) -> (Vec<Action>, Option<Action>) {
        let mut stick = [Stick { range: Some((0, 65535)), pressed: 0, at: 0.0 }; 2];
        let (mut held, mut actions, mut pad) = (None, Vec::new(), 0);
        for &(kind, code, value) in events {
            event(kind, code, value, &mut stick, &mut held, &mut actions, &mut pad);
        }
        (actions, held.map(|(a, _)| a))
    }

    #[test]
    fn keys_press_and_release() {
        assert_eq!(feed(&[(EV_KEY, KEY_RIGHT, 1)]), (vec![Action::Right], Some(Action::Right)));
        assert_eq!(feed(&[(EV_KEY, KEY_RIGHT, 1), (EV_KEY, KEY_RIGHT, 2), (EV_KEY, KEY_RIGHT, 0)]), (vec![Action::Right], None));
        assert_eq!(feed(&[(EV_KEY, BTN_SOUTH, 1), (EV_KEY, BTN_SOUTH, 0)]), (vec![Action::Accept], None));
    }

    /// The TV's remote: its colours as the pad's, the channel keys as the
    /// bumpers, its root menu as the Xbox button.
    #[test]
    fn the_tvs_remote() {
        let pressed = |code| feed(&[(EV_KEY, code, 1), (EV_KEY, code, 0)]).0;
        assert_eq!(pressed(KEY_GREEN), [Action::Accept]);
        assert_eq!(pressed(KEY_RED), [Action::Back]);
        assert_eq!(pressed(KEY_CHANNELUP), [Action::NextTab]);
        assert_eq!(pressed(KEY_PLAYPAUSE), [Action::Menu]);
        assert_eq!(pressed(KEY_ROOT_MENU), [Action::Guide]);
    }

    /// The Xbox button: let go, the menu's Guide; held, waiting to mean sleep.
    #[test]
    fn the_xbox_button_held_means_sleep() {
        assert_eq!(feed(&[(EV_KEY, BTN_MODE, 1), (EV_KEY, BTN_MODE, 0)]), (vec![Action::Guide], None));
        assert_eq!(feed(&[(EV_KEY, BTN_MODE, 1)]), (vec![], Some(Action::GuideHold)));
    }

    /// The Xbox button with RB or RT, in either order, is fast forward while both are held: no
    /// press, no menu as it goes, no sleep; and while it is held the pad's buttons are not the game's.
    #[test]
    fn the_xbox_button_with_a_right_shoulder_is_fast_forward() {
        let chord = [(EV_KEY, BTN_MODE, 1), (EV_KEY, BTN_TR, 1), (EV_KEY, BTN_TR, 0), (EV_KEY, BTN_MODE, 0)];
        assert_eq!(feed(&chord), (vec![], None));
        let other_way = [(EV_KEY, BTN_TR2, 1), (EV_KEY, BTN_MODE, 1), (EV_KEY, BTN_MODE, 0)];
        assert_eq!(feed(&other_way), (vec![Action::NextPage], None), "RT was the game's until the Xbox button");
        assert_eq!(feed(&[(EV_KEY, BTN_MODE, 1), (EV_KEY, BTN_TR, 1)]), (vec![], None), "held: not asleep");

        let mut input = Input::with(None);
        input.place(device("pad a", true));
        input.place(device("pad b", true));
        input.devices[0].pad = Action::Guide.bit() | Action::NextTab.bit();
        input.devices[1].pad = Action::Accept.bit();
        assert!(input.fast_forward());
        assert_eq!(input.players(), [0, Action::Accept.bit(), 0, 0], "the chord is nobody's play");
        input.devices[0].pad = Action::Guide.bit();
        assert!(!input.fast_forward());
        input.devices[0].pad = Action::NextTab.bit();
        assert!(!input.fast_forward());
        assert_eq!(input.players()[0], Action::NextTab.bit());
    }

    /// The Xbox button with LB, in either order, is a quick save, once a press: no LB, no menu as the
    /// Xbox button goes, no sleep; LB again with it held saves again.
    #[test]
    fn the_xbox_button_with_lb_is_a_quick_save() {
        let chord = [(EV_KEY, BTN_MODE, 1), (EV_KEY, BTN_TL, 1), (EV_KEY, BTN_TL, 0), (EV_KEY, BTN_MODE, 0)];
        assert_eq!(feed(&chord), (vec![Action::QuickSave], None));
        let other_way = [(EV_KEY, BTN_TL, 1), (EV_KEY, BTN_MODE, 1), (EV_KEY, BTN_MODE, 0), (EV_KEY, BTN_TL, 0)];
        assert_eq!(feed(&other_way), (vec![Action::PrevTab, Action::QuickSave], None), "LB was the game's until the Xbox button");
        let twice = [(EV_KEY, BTN_MODE, 1), (EV_KEY, BTN_TL, 1), (EV_KEY, BTN_TL, 0), (EV_KEY, BTN_TL, 1)];
        assert_eq!(feed(&twice), (vec![Action::QuickSave, Action::QuickSave], None), "held: not asleep");
        assert_eq!(feed(&[(EV_KEY, BTN_TL, 1), (EV_KEY, BTN_TL, 0)]), (vec![Action::PrevTab], None));
    }

    /// The handheld's power button: let go, Power (sleep); held, waiting to mean its menu. Its
    /// volume keys repeat while held, as a direction does.
    #[test]
    fn the_handhelds_keys() {
        assert_eq!(feed(&[(EV_KEY, KEY_POWER, 1), (EV_KEY, KEY_POWER, 0)]), (vec![Action::Power], None));
        assert_eq!(feed(&[(EV_KEY, KEY_POWER, 1)]), (vec![], Some(Action::PowerHold)));
        assert_eq!(feed(&[(EV_KEY, KEY_VOLUMEUP, 1)]), (vec![Action::VolumeUp], Some(Action::VolumeUp)));
        assert_eq!(feed(&[(EV_KEY, KEY_VOLUMEDOWN, 1), (EV_KEY, KEY_VOLUMEDOWN, 0)]), (vec![Action::VolumeDown], None));
        // The headphone jack's switch: in and out, never held.
        let jack = [(EV_SW, SW_HEADPHONE_INSERT, 1), (EV_SW, SW_HEADPHONE_INSERT, 0)];
        assert_eq!(feed(&jack), (vec![Action::JackIn, Action::JackOut], None));
    }

    #[test]
    fn menu_is_a_modifier_across_devices_until_released() {
        let (mut keys, mut held, mut actions) = (HandheldKeys::default(), None, Vec::new());
        for (own, code, value) in [
            (true, BTN_MODE, 1),
            (false, KEY_VOLUMEUP, 1), (false, KEY_VOLUMEUP, 0),
            (false, KEY_VOLUMEUP, 1), (false, KEY_VOLUMEUP, 0),
            (false, KEY_VOLUMEDOWN, 1),
            // Releasing Menu before the volume key still stops the brightness repeat.
            (true, BTN_MODE, 0), (false, KEY_VOLUMEDOWN, 0),
        ] {
            assert!(keys.event(code, value, own, &mut held, &mut actions));
        }
        assert_eq!(actions, [Action::BrightnessUp, Action::BrightnessUp, Action::BrightnessDown]);
        assert!(held.is_none());
        actions.clear();
        for (own, code, value) in [
            (false, KEY_VOLUMEUP, 1), (false, KEY_VOLUMEUP, 0),
            (true, BTN_MODE, 1), (true, BTN_MODE, 0),
        ] {
            keys.event(code, value, own, &mut held, &mut actions);
        }
        assert_eq!(actions, [Action::VolumeUp, Action::Guide]);
        assert!(!keys.event(BTN_MODE, 1, false, &mut held, &mut actions), "a Bluetooth pad keeps its Xbox button");

        // Menu with R1 on the handheld's own pad: held on the pad for fast forward, no press, no Guide.
        actions.clear();
        let mut pad = 0;
        keys.event(BTN_MODE, 1, true, &mut held, &mut actions);
        assert!(keys.fast(BTN_TR, 1, true, &mut pad));
        assert_eq!(pad, Action::NextTab.bit());
        assert!(!keys.fast(BTN_TR, 1, false, &mut pad), "another pad's R1 is its own");
        keys.event(BTN_MODE, 0, true, &mut held, &mut actions);
        assert!(actions.is_empty(), "Menu after fast forward opens nothing");
        assert!(!keys.fast(BTN_TR2, 1, true, &mut pad), "without Menu, R2 is the game's");

        // Menu with L1 on its own pad: a quick save, and Menu then opens nothing.
        keys.event(BTN_MODE, 1, true, &mut held, &mut actions);
        assert!(keys.event(BTN_TL, 1, true, &mut held, &mut actions));
        keys.event(BTN_MODE, 0, true, &mut held, &mut actions);
        assert_eq!(actions, [Action::QuickSave]);
        assert!(!keys.event(BTN_TL, 1, true, &mut held, &mut actions), "without Menu, L1 is the game's");
        keys.event(BTN_MODE, 1, true, &mut held, &mut actions);
        assert!(!keys.event(BTN_TL, 1, false, &mut held, &mut actions), "another pad's L1 is its own");
    }

    /// The handheld's own pad: known by its name, Player 1 before a pad that came first, and its
    /// buttons by their letters (its driver gives A, on the right, as the Xbox pad's B).
    #[test]
    fn the_handhelds_pad_is_player_one_by_its_letters() {
        let mut input = Input::with(None);
        input.place(device("aa:bb", true));
        let mut own = device("event2", true);
        own.label = "TRIMUI Player1".into();
        input.place(own);
        assert_eq!(players(&input), [("aa:bb", 0), ("event2", 1)], "not known as the handheld's yet");
        let swaps = Builtin { name: "trimui".into(), swap_ab: true, swap_xy: true };
        input.use_builtin(swaps);
        assert!(input.has_builtin());
        assert_eq!(players(&input), [("aa:bb", 1), ("event2", 0)]);
        assert_eq!(input.order(), [BUILTIN, "aa:bb"]);
        assert_eq!(input.builtin_player(), Some(0));
        assert_eq!(input.seats()[0].map(|s| s.id), Some(BUILTIN));
        // A on the right comes as BTN_EAST, the Xbox pad's B: it is A here.
        assert_eq!(letters(BTN_EAST, (true, true)), BTN_SOUTH);
        assert_eq!(letters(BTN_SOUTH, (true, true)), BTN_EAST);
        assert_eq!((letters(BTN_X, (true, true)), letters(BTN_Y, (false, true))), (BTN_Y, BTN_X));
        assert_eq!(letters(BTN_SOUTH, (false, false)), BTN_SOUTH, "a Bluetooth pad's are as they come");
        input.seat(&["aa:bb".into(), BUILTIN.into()]);
        input.keep();
        assert_eq!(input.builtin_player(), Some(1), "the handheld motor follows the chosen seat");
        input.place(device("cc:dd", true));
        assert_eq!(input.builtin_player(), Some(1), "a new Bluetooth pad preserves that seat");
    }

    #[test]
    fn pad_holds_buttons() {
        let mut stick = [Stick { range: Some((0, 65535)), pressed: 0, at: 0.0 }; 2];
        let (mut held, mut actions, mut pad) = (None, Vec::new(), 0);
        let mut feed = |kind, code, value| event(kind, code, value, &mut stick, &mut held, &mut actions, &mut pad);
        feed(EV_KEY, BTN_SOUTH, 1);
        feed(EV_ABS, ABS_HAT0X, -1);
        feed(EV_KEY, BTN_SOUTH, 2);
        assert_eq!(pad, Action::Accept.bit() | Action::Left.bit());
        let mut feed = |kind, code, value| event(kind, code, value, &mut stick, &mut held, &mut actions, &mut pad);
        feed(EV_ABS, ABS_HAT0X, 0);
        feed(EV_KEY, BTN_SOUTH, 0);
        assert_eq!(pad, 0);
    }

    /// The press that chose Resume in solui's menu is in the host's buffer when it flushes, its release
    /// not yet made: the game does not get that press, but the next one.
    #[test]
    fn a_button_down_when_the_input_comes_back_is_not_the_games() {
        let mut input = Input::with(None);
        let mut pad = wired(&mut input, "pad a", true);
        send(&mut pad, &[(EV_KEY, BTN_SOUTH, 1), (EV_KEY, BTN_TR, 1)]);
        flushed(&mut input, kernel(&[BTN_SOUTH, BTN_TR]));
        assert_eq!(input.pad(), Action::Accept.bit() | Action::NextTab.bit(), "they are held, in fact");
        assert_eq!(input.players(), [0; PLAYERS]);
        assert!(input.actions.is_empty() && input.held.is_none(), "the menus act on none of it");

        // A is let go and pressed again at once, RB held on.
        send(&mut pad, &[(EV_KEY, BTN_SOUTH, 0), (EV_KEY, BTN_SOUTH, 1)]);
        input.read();
        assert_eq!(input.players()[0], Action::Accept.bit(), "a new press is the game's");
        send(&mut pad, &[(EV_KEY, BTN_TR, 0)]);
        input.read();
        assert_eq!(input.players()[0], Action::Accept.bit());
        send(&mut pad, &[(EV_KEY, BTN_TR, 1)]);
        input.read();
        assert_eq!(input.players()[0], Action::Accept.bit() | Action::NextTab.bit());
    }

    /// A release the kernel dropped, a press that is not in the books yet: after a flush the buttons
    /// and axes are the physical ones.
    #[test]
    fn a_flush_takes_the_buttons_and_axes_from_the_kernel() {
        let mut input = Input::with(None);
        let mut pad = wired(&mut input, "pad a", true);
        // A was let go inside the menu, its release lost; the stick still points left in the books.
        let d = &mut input.devices[0];
        d.pad = Action::Accept.bit() | Action::Left.bit();
        d.stick[0].pressed = -1;
        d.stick[0].at = -1.0;
        d.right[0].at = 1.0;
        let mut now = kernel(&[BTN_START, BTN_DPAD_LEFT]);
        // The left stick is down, the hat (a pad without one reads zero) and the right stick are up.
        now.stick[1] = Some(65535);
        now.right[1] = Some(0);
        flushed(&mut input, now);
        let d = &input.devices[0];
        let down = Action::Menu.bit() | Action::Left.bit() | Action::Down.bit();
        assert_eq!(d.pad, down, "a d-pad of keys is not let go by the hat at rest");
        assert_eq!((d.stick[0].pressed, d.stick[1].pressed), (0, 1));
        assert!(d.stick[0].at.abs() < 1e-3 && d.right[0].at.abs() < 1e-3 && (d.right[1].at + 1.0).abs() < 1e-3);
        assert_eq!(input.players()[0], 0, "all of it was down as the input came back");
        assert_eq!(input.devices[0].stick_directions(), Action::Down.bit());
        // What was held in the books and is not down is the game's again at its next press.
        send(&mut pad, &[(EV_KEY, BTN_SOUTH, 1)]);
        input.read();
        assert_eq!(input.players()[0], Action::Accept.bit());
    }

    /// Events the kernel dropped (SYN_DROPPED): a release among them leaves no button held, no
    /// direction repeating.
    #[test]
    fn dropped_events_are_made_up_from_the_kernel() {
        let mut input = Input::with(None);
        let mut pad = wired(&mut input, "pad a", true);
        send(&mut pad, &[(EV_KEY, KEY_RIGHT, 1), (EV_KEY, BTN_SOUTH, 1), (EV_SYN, SYN_DROPPED, 0)]);
        read(&mut input, kernel(&[]));
        assert!(!input.devices[0].resync, "made up once");
        assert_eq!(input.pad(), 0);
        assert!(input.held.is_none(), "no repeat of a direction no one holds");

        // The release that was dropped was of another button: the direction goes on.
        send(&mut pad, &[(EV_KEY, KEY_RIGHT, 1), (EV_SYN, SYN_DROPPED, 0)]);
        read(&mut input, kernel(&[KEY_RIGHT, BTN_X]));
        assert_eq!(input.pad(), Action::Right.bit() | Action::X.bit());
        assert_eq!(input.held.map(|(a, _)| a), Some(Action::Right));
        // The game keeps what it held: only a flush leaves buttons to it that were down before.
        assert_eq!(input.players()[0], Action::Right.bit() | Action::X.bit());
        // The Xbox button's release was lost: it does not mean sleep when its time comes.
        send(&mut pad, &[(EV_KEY, BTN_MODE, 1)]);
        input.read();
        assert_eq!(input.held.map(|(a, _)| a), Some(Action::GuideHold));
        send(&mut pad, &[(EV_SYN, SYN_DROPPED, 0)]);
        read(&mut input, kernel(&[KEY_RIGHT, BTN_X]));
        assert!(input.held.is_none());
        // No SYN_DROPPED, no resync: the books are not changed by what the kernel says.
        send(&mut pad, &[(EV_KEY, BTN_Y, 1)]);
        read(&mut input, kernel(&[]));
        assert_eq!(input.pad(), Action::Right.bit() | Action::X.bit() | Action::Y.bit());
    }

    #[test]
    fn analog_triggers_are_buttons_and_leave_the_right_stick_alone() {
        use Action::*;
        for (right, lt, rt, max) in [
            ((ABS_RX, ABS_RY), ABS_Z, ABS_RZ, 255),
            ((ABS_Z, ABS_RZ), ABS_BRAKE, ABS_GAS, 1023),
        ] {
            let mut input = Input::with(None);
            let mut pad = wired(&mut input, "analog", true);
            let device = &mut input.devices[0];
            device.right_axes = right;
            device.triggers = trigger_axes(&bits(&[]), right, |code| {
                (code == lt || code == rt).then_some((0, max))
            });
            send(&mut pad, &[(EV_ABS, right.1, 65535), (EV_ABS, lt, max), (EV_ABS, rt, max)]);
            input.read();
            assert_eq!(input.triggers()[0], (255, 255));
            assert_eq!(input.player_buttons()[0], PrevPage.bit() | NextPage.bit());
            assert_eq!(input.right_sticks()[0].1, 1.0);
            send(&mut pad, &[(EV_ABS, rt, max / 2), (EV_ABS, rt, max), (EV_ABS, lt, 0)]);
            input.read();
            assert_eq!(input.actions, [PrevPage, NextPage], "no repeated presses while held");
            assert_eq!(input.player_buttons()[0], NextPage.bit());

            let mut now = kernel(&[]);
            now.triggers = [Some(max), Some(0)];
            send(&mut pad, &[(EV_SYN, SYN_DROPPED, 0)]);
            read(&mut input, now);
            assert_eq!(input.player_buttons()[0], PrevPage.bit());
            assert_eq!(input.triggers()[0], (255, 0));
            send(&mut pad, &[(EV_ABS, lt, 0), (EV_KEY, BTN_MODE, 1), (EV_ABS, rt, max)]);
            input.read();
            assert!(input.fast_forward());
            assert_eq!(input.player_buttons()[0], 0);
            assert_eq!(input.triggers()[0], (0, 0));
        }
    }

    #[test]
    fn analog_travel_wins_over_the_key_only_where_there_is_an_axis() {
        let mut input = Input::with(None);
        let mut pad = wired(&mut input, "mixed", true);
        let device = &mut input.devices[0];
        let keys = bits(&[BTN_TL2, BTN_TR2]);
        let z = |code| (code == ABS_Z).then_some((-512, 512));
        let stick = trigger_axes(&keys, (ABS_Z, ABS_RZ), z);
        assert!(stick.iter().all(Option::is_none));
        device.right_axes = (ABS_RX, ABS_RY);
        device.triggers = trigger_axes(&keys, device.right_axes, z);
        send(&mut pad, &[(EV_ABS, ABS_Z, 0), (EV_KEY, BTN_TL2, 1), (EV_KEY, BTN_TR2, 1)]);
        input.read();
        assert_eq!(input.triggers()[0], (128, 255));
        send(&mut pad, &[(EV_ABS, ABS_Z, 540)]);
        input.read();
        assert_eq!(input.triggers()[0], (255, 255));
        assert_eq!(input.actions, [Action::PrevPage, Action::NextPage]);
        let mut now = kernel(&[BTN_TL2, BTN_TR2]);
        now.triggers = [Some(512), None];
        flushed(&mut input, now);
        assert_eq!(input.triggers()[0], (0, 0));
        send(&mut pad, &[(EV_ABS, ABS_Z, -512), (EV_KEY, BTN_TL2, 0), (EV_ABS, ABS_Z, -256)]);
        input.read();
        assert_eq!(input.triggers()[0], (64, 0));
    }

    /// A held direction repeats at 9 Hz, and each repeat counts as input: it ends with the device that
    /// pressed it, or the lost pad's screen would never dim and the console never sleep.
    #[test]
    fn a_direction_does_not_repeat_after_its_device_is_gone() {
        let mut input = Input::with(None);
        let mut a = wired(&mut input, "pad a", true);
        let b = wired(&mut input, "pad b", true);
        send(&mut a, &[(EV_KEY, KEY_RIGHT, 1)]);
        input.read();
        assert_eq!(input.held.map(|(a, _)| a), Some(Action::Right));
        // The other pad goes: the direction is still held on this one.
        drop(b);
        input.read();
        assert_eq!(input.pads(), 1);
        assert_eq!(input.held.map(|(a, _)| a), Some(Action::Right));
        // The next press is on the other one.
        let mut c = wired(&mut input, "pad c", true);
        send(&mut c, &[(EV_KEY, KEY_DOWN, 1)]);
        input.read();
        assert_eq!(input.held.map(|(a, _)| a), Some(Action::Down));
        drop(a);
        input.read();
        assert_eq!(input.held.map(|(a, _)| a), Some(Action::Down), "not that pad's");
        drop(c);
        input.read();
        assert_eq!(input.pads(), 0);
        assert!(input.held.is_none());
        assert!(input.wait(Some(Duration::ZERO)).is_empty());
    }

    /// A node named twice (the listing and the watch, or two creates inotify did not merge) is one
    /// device, not two players; one that went and whose node a new device took is replaced.
    #[test]
    fn a_node_is_opened_once() {
        let dir = std::env::temp_dir().join(format!("solui-input-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for node in ["event7", "event8"] {
            // Opened read and write without end of file, as an input device is.
            rustix::fs::mknodat(rustix::fs::CWD, dir.join(node), rustix::fs::FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
        }
        let dir = dir.to_str().unwrap();
        let mut input = Input::with(None);
        input.add_in(dir, "event7".into(), false);
        input.add_in(dir, "event7".into(), false);
        assert_eq!(players(&input), [("event7", 0)]);

        // One that went, its node taken by a new device before the books knew.
        let _kernel = wired(&mut input, "event8", true);
        input.devices[1].pad = Action::Accept.bit();
        input.devices[1].fd = rustix::fs::open("/dev/null", OFlags::WRONLY, Mode::empty()).unwrap();
        input.add_in(dir, "event8".into(), false);
        assert_eq!(players(&input), [("event7", 0), ("event8", 0)]);
        assert_eq!((input.pads(), input.devices[1].pad), (0, 0), "the new one, not the old");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A device with an X and a Y is a pad only if it has a pad's buttons and is no touchpad or motion
    /// sensor, whose position and tilt would read as a stick held in a direction.
    #[test]
    fn only_a_device_with_a_pads_buttons_is_a_pad() {
        let pad = |keys: &[u16], props: &[u16]| gamepad(&bits(keys), &bits(props));
        let xbox = [BTN_SOUTH, BTN_EAST, BTN_X, BTN_Y, BTN_TL, BTN_TR, BTN_SELECT, BTN_START, BTN_MODE, BTN_THUMBR];
        assert!(pad(&xbox, &[]), "an Xbox pad over USB or Bluetooth");
        assert!(pad(&[BTN_JOYSTICK, BTN_JOYSTICK + 1], &[]), "a joystick");
        assert!(pad(&[BTN_THUMBR], &[]) && !pad(&[BTN_THUMBR + 1], &[]) && !pad(&[BTN_JOYSTICK - 1], &[]));
        // A touchpad (also the one on a keyboard), a pad's own, a mouse and a motion sensor.
        let touchpad = [0x110, 0x145, 0x14a, 0x14d, KEY_ESC, KEY_ENTER];
        assert!(!pad(&touchpad, &[INPUT_PROP_POINTER, 2]));
        assert!(!pad(&touchpad, &[]), "no stick's buttons, whatever it says");
        assert!(!pad(&[], &[INPUT_PROP_ACCELEROMETER]));
        assert!(!pad(&[0x100, 0x101], &[]), "BTN_MISC is a space mouse's");
        // A pad that says it is a pointer, or a motion sensor, is not one.
        assert!(!pad(&xbox, &[INPUT_PROP_POINTER]) && !pad(&xbox, &[INPUT_PROP_ACCELEROMETER]));
        assert!(pad(&xbox, &[1, 5]), "other properties are nothing to it");
        assert_eq!(EVIOCGPROP, 0x8004_4509);
        assert_eq!(EVIOCGBIT_KEY, 0x8060_4521);
    }

    /// On the handheld its own pad's Menu and its volume keys are HandheldKeys' (their release does not
    /// reach the pad), and its codes follow its letters: neither may be found held in the pad.
    #[test]
    fn the_handhelds_keys_are_not_found_held_by_a_flush() {
        let mut input = Input::with(None);
        let _pad = wired(&mut input, "event2", true);
        input.devices[0].label = "TRIMUI Player1".into();
        input.use_builtin(Builtin { name: "trimui".into(), swap_ab: true, swap_xy: true });
        assert!(input.has_builtin());
        flushed(&mut input, kernel(&[BTN_MODE, KEY_VOLUMEUP, BTN_EAST, BTN_X]));
        assert_eq!(input.devices[0].pad, Action::Accept.bit() | Action::Y.bit());
    }

    /// EVIOCGKEY's number, which carries the size of the keys' bits.
    #[test]
    fn eviocgkey_as_linux_has_it() {
        assert_eq!(EVIOCGKEY, 0x8060_4518);
    }

    #[test]
    fn hat_lets_go_of_its_direction() {
        assert_eq!(feed(&[(EV_ABS, ABS_HAT0Y, 1), (EV_ABS, ABS_HAT0Y, 0)]), (vec![Action::Down], None));
        assert_eq!(feed(&[(EV_ABS, ABS_HAT0X, -1), (EV_ABS, ABS_HAT0Y, 0)]), (vec![Action::Left], Some(Action::Left)));
    }

    /// A device on /dev/null, a pad (with a stick) or not; its name is its
    /// Bluetooth address.
    fn device(name: &str, pad: bool) -> Device {
        let fd = rustix::fs::open("/dev/null", OFlags::RDONLY, Mode::empty()).unwrap();
        let range = pad.then_some((0, 65535));
        let stick = [Stick { range, pressed: 0, at: 0.0 }; 2];
        let right_axes = (ABS_RX, ABS_RY);
        let (label, uniq, phys) = ("Xbox Wireless Controller".into(), name.into(), String::new());
        let (pad, player, masked, resync, rumble, rumbling, short, greet, builtin) = (0, 0, 0, false, None, false, None, false, false);
        let name = name.into();
        Device {
            sony: None, name, label, uniq, phys, fd, pad, player, masked, resync, rumble, rumbling, short, greet, builtin, stick, right: stick,
            right_axes, triggers: [None; 2],
        }
    }

    /// A pad (or not) whose events come over a socket, as a kernel's would: the end to write them to.
    fn wired(input: &mut Input, name: &str, pad: bool) -> UnixStream {
        let (kernel, ours) = UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let mut device = device(name, pad);
        device.fd = ours.into();
        input.place(device);
        kernel
    }

    /// Events as the kernel queues them: the time, the type, the code and the value.
    fn send(kernel: &mut UnixStream, events: &[(u16, u16, i32)]) {
        let mut bytes = Vec::new();
        for &(kind, code, value) in events {
            let mut e = [0u8; EVENT_SIZE];
            e[2 * LONG..2 * LONG + 2].copy_from_slice(&kind.to_ne_bytes());
            e[2 * LONG + 2..2 * LONG + 4].copy_from_slice(&code.to_ne_bytes());
            e[2 * LONG + 4..].copy_from_slice(&value.to_ne_bytes());
            bytes.extend(e);
        }
        kernel.write_all(&bytes).unwrap();
    }

    #[test]
    fn sony_face_buttons_keep_their_positions_with_an_xbox_pad_beside_them() {
        assert_eq!(playstation_model([3, 0x054c, 0x05c4, 0]), Some("DualShock 4"));
        assert_eq!(playstation_model([5, 0x054c, 0x09cc, 0]), Some("DualShock 4"));
        assert_eq!(playstation_model([5, 0x054c, 0x0df2, 0]), Some("DualSense Edge"));
        assert_eq!(playstation_model([5, 0x045e, 0x0ce6, 0]), None);
        let mut input = Input::with(None);
        let mut ps = wired(&mut input, "ps", true);
        let mut xbox = wired(&mut input, "xbox", true);
        input.devices[0].sony = playstation_model([5, 0x054c, 0x0ce6, 0]);
        assert_eq!(input.seats()[0].unwrap().label, "DualSense");
        send(&mut ps, &[(EV_KEY, BTN_SOUTH, 1), (EV_KEY, BTN_EAST, 1), (EV_KEY, 0x134, 1), (EV_KEY, 0x133, 1),
            (EV_KEY, BTN_START, 1), (EV_KEY, BTN_SELECT, 1), (EV_KEY, BTN_MODE, 1), (EV_KEY, BTN_MODE, 0)]);
        send(&mut xbox, &[(EV_KEY, BTN_X, 1)]);
        input.read();
        use Action::*;
        assert_eq!(input.actions, [Accept, Back, X, Y, Menu, View, Guide, X]);
        flushed(&mut input, kernel(&[0x134]));
        assert_eq!(input.devices[0].pad, X.bit());
        assert_eq!(input.devices[1].pad, Y.bit());
    }

    /// What the kernel would say of a pad with these keys down and its sticks centred.
    fn kernel(down: &[u16]) -> State {
        State { keys: bits(down), stick: [Some(32767); 2], hat: [Some(0); 2], right: [Some(32767); 2], triggers: [None; 2] }
    }

    /// An EVIOCG* ioctl's bits with these set.
    fn bits<const N: usize>(set: &[u16]) -> [u8; N] {
        let mut bits = [0; N];
        for &n in set {
            bits[usize::from(n / 8)] |= 1 << (n % 8);
        }
        bits
    }

    /// As Input::flush, with the kernel saying so.
    fn flushed(input: &mut Input, now: State) {
        input.flush_with(&move |_| Some(State { keys: now.keys, ..now }));
    }

    fn read(input: &mut Input, now: State) {
        input.read_with(&move |_| Some(State { keys: now.keys, ..now }));
    }

    /// The devices' players, by name.
    fn players(input: &Input) -> Vec<(&str, usize)> {
        input.devices.iter().map(|d| (d.name.as_str(), d.player)).collect()
    }

    /// One goes, as Input::read lets it go.
    fn gone(input: &mut Input, name: &str) {
        input.devices.retain(|d| d.name != name);
        input.seat_all();
    }

    /// Each pad is a player, in the order they came; the remote plays as
    /// the first; the menus take every device's buttons.
    #[test]
    fn pads_are_players() {
        let mut input = Input::with(None);
        input.place(device("remote", false));
        input.place(device("pad a", true));
        input.place(device("pad b", true));
        assert_eq!(players(&input), [("remote", 0), ("pad a", 0), ("pad b", 1)]);
        assert_eq!(input.pads(), 2);
        input.devices[0].pad = Action::Menu.bit();
        input.devices[1].pad = Action::Accept.bit();
        input.devices[2].pad = Action::Back.bit() | Action::Left.bit();
        assert_eq!(input.players(), [Action::Menu.bit() | Action::Accept.bit(), Action::Back.bit() | Action::Left.bit(), 0, 0]);
        assert_eq!(input.pad(), Action::Menu.bit() | Action::Accept.bit() | Action::Back.bit() | Action::Left.bit());
        // The second pad's stick tilted left: its Left is the stick's, not its d-pad's.
        input.devices[2].stick[0].pressed = -1;
        assert_eq!(input.player_buttons()[1], Action::Back.bit());
        let seat = |id| Some(Seat { id, label: "Xbox Wireless Controller" });
        assert_eq!(input.seats(), [seat("pad a"), seat("pad b"), None, None]);
    }

    /// In the menus the first pad gone moves the second up to Player 1, and
    /// a new one comes after; it comes back where the order has it.
    #[test]
    fn the_menus_seat_by_the_order() {
        let mut input = Input::with(None);
        input.place(device("pad a", true));
        input.place(device("pad b", true));
        assert!(input.reordered());
        gone(&mut input, "pad a");
        input.place(device("pad c", true));
        assert_eq!(players(&input), [("pad b", 0), ("pad c", 1)]);
        input.place(device("pad a", true));
        assert_eq!(players(&input), [("pad b", 1), ("pad c", 2), ("pad a", 0)]);
        assert!(input.reordered());
        assert_eq!(input.seated(), 3);
        assert_eq!(input.order(), ["pad a", "pad b", "pad c"]);
        assert!(!input.reordered());
    }

    /// The order from the start before: the pads take their numbers by it,
    /// whichever connects first.
    #[test]
    fn the_order_outlives_a_start() {
        let mut input = Input::with(None);
        input.prefer(vec!["pad b".into(), "pad a".into()]);
        input.place(device("pad a", true));
        assert_eq!(players(&input), [("pad a", 0)]);
        input.place(device("pad b", true));
        assert_eq!(players(&input), [("pad a", 1), ("pad b", 0)]);
        assert!(!input.reordered());
        // One the order does not know goes after.
        input.place(device("pad c", true));
        assert_eq!(input.devices[2].player, 2);
        assert!(input.reordered());
    }

    /// In a game a pad keeps its player: one gone leaves its seat, a new one
    /// takes the first free seat, and one back takes the next.
    #[test]
    fn a_game_keeps_the_seats() {
        let mut input = Input::with(None);
        input.place(device("pad a", true));
        input.place(device("pad b", true));
        input.keep();
        gone(&mut input, "pad a");
        assert_eq!(players(&input), [("pad b", 1)]);
        // Both controllers stay plugged in, the first waiting for its pad.
        assert_eq!((input.pads(), input.seated()), (1, 2));
        // A drop and back: its own seat, still free.
        gone(&mut input, "pad b");
        input.place(device("pad b", true));
        assert_eq!(players(&input), [("pad b", 1)]);
        input.place(device("pad c", true));
        input.place(device("pad a", true));
        assert_eq!(players(&input), [("pad b", 1), ("pad c", 0), ("pad a", 2)]);
    }

    /// Ustaw graczy: who plays as whom, in the menus by the order, in a
    /// game by the seats, which wait for a pad not here yet.
    #[test]
    fn seating_the_players() {
        let mut input = Input::with(None);
        input.place(device("pad a", true));
        input.place(device("pad b", true));
        input.place(device("pad c", true));
        input.reordered();
        input.seat(&["pad c".into(), "pad a".into()]);
        assert_eq!(players(&input), [("pad a", 1), ("pad b", 2), ("pad c", 0)]);
        assert_eq!(input.order(), ["pad c", "pad a", "pad b"]);
        assert!(input.reordered());
        input.keep();
        input.seat(&["pad b".into(), String::new(), "pad d".into(), "pad a".into()]);
        assert_eq!(players(&input), [("pad a", 3), ("pad b", 0), ("pad c", 1)]);
        input.place(device("pad d", true));
        assert_eq!(input.devices[3].player, 2);
    }

    /// A part of a pad that is not one (its Share button's device) plays as
    /// the pad; past four pads the rest play as the fourth.
    #[test]
    fn a_pads_other_device_and_a_fifth_pad() {
        let mut input = Input::with(None);
        for name in ["pad a", "pad b", "pad c", "pad d", "pad e"] {
            input.place(device(name, true));
        }
        input.place(device("pad b", false));
        let all: Vec<usize> = input.devices.iter().map(|d| d.player).collect();
        assert_eq!(all, [0, 1, 2, 3, 3, 1]);
    }

    /// struct ff_effect's size, which EVIOCSFF's number carries.
    #[test]
    fn ff_effect_as_linux_has_it() {
        assert_eq!(size_of::<FfEffect>(), if cfg!(target_pointer_width = "64") { 48 } else { 44 });
    }

    /// Each player's own stick steers a game that takes sticks.
    #[test]
    fn each_players_stick() {
        let mut input = Input::with(None);
        input.place(device("pad a", true));
        input.place(device("pad b", true));
        input.devices[1].stick[0].at = 1.0;
        input.devices[0].stick[1].at = -0.5;
        assert_eq!(input.sticks(), [(0.0, -0.5), (1.0, 0.0), (0.0, 0.0), (0.0, 0.0)]);
    }

    #[test]
    fn stick_has_hysteresis() {
        let tilt = |x: f32| (EV_ABS, ABS_X, ((x + 1.0) / 2.0 * 65535.0) as i32);
        // Under the press threshold: nothing; past it: once, however long.
        assert_eq!(feed(&[tilt(0.5)]), (vec![], None));
        assert_eq!(feed(&[tilt(0.7), tilt(0.9), tilt(0.5)]), (vec![Action::Right], Some(Action::Right)));
        // Back under the release threshold lets go; the other way presses that way.
        assert_eq!(feed(&[tilt(0.7), tilt(0.2)]), (vec![Action::Right], None));
        assert_eq!(feed(&[tilt(0.7), tilt(-0.8), tilt(-0.8)]), (vec![Action::Right, Action::Left], Some(Action::Left)));
    }
}
