//! Pairs a gamepad over Bluetooth, through BlueZ on the system D-Bus, for the
//! frontend's pairing screens. solui runs `sold pad pair` while one of them
//! is open and reads a line on stdout for each stage:
//!
//!   searching          discovery is on, waiting for a pad in pairing mode
//!   found NAME         a pad answered
//!   pairing
//!   paired ADDRESS     bonded and trusted, HID connection requested for Classic
//!   failed REASON      then searching again
//!
//! It ends after `paired`, or when killed (the screen closed): BlueZ stops a
//! client's discovery when it leaves the bus.
//!
//! `sold pad off` lets go of the pads connected, as the console goes to
//! sleep: an Xbox pad the host disconnects turns itself off, and its Xbox
//! button turns it on again, when it connects back by itself. It prints
//! `off N`, the pads it let go of.
//!
//! `sold pad battery` prints the charge of each pad connected that tells it,
//! a line each, as `battery ADDRESS PERCENT` with the address in lowercase
//! (as the kernel has it for the pad's input device, its uniq), or
//! `battery -` when none does: an Xbox pad over BLE tells it through its
//! Battery Service, which BlueZ has as Battery1.
//!
//! What the pads need, found with an Xbox Series pad on a Pi 5:
//! - BlueZ with `Privacy = device` (/etc/bluetooth/main.conf), so pairing
//!   hands the pad the host's identity key; without it the pad never leaves
//!   pairing mode, sends nothing and forgets the host when turned off;
//! - a pad pressed into pairing mode has new keys, so a bond left from
//!   before makes every connection fail on the old key (BlueZ retrying each
//!   second): such a bond is removed, and the pad is paired anew;
//! - pair and trust only: connecting as well, while the pad drops and comes
//!   back after pairing, starts a second bonding that fails;
//! - an agent: the pad pairs by LE Secure Connections' Just Works, which the
//!   kernel asks BlueZ to confirm. BlueZ confirms it by itself for a Pair
//!   call, but only when the caller has an agent, and rejects it otherwise
//!   (*Numeric comparison failed*, seen on the Zero 2 W with no bluetoothctl
//!   open to lend its default agent).

use std::collections::HashMap;
use std::error::Error;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dbus::arg::{PropMap, RefArg, Variant};
use dbus::blocking::stdintf::org_freedesktop_dbus::{ObjectManager, Properties};
use dbus::blocking::{Connection, Proxy};
use dbus::channel::{MatchingReceiver, Sender};
use dbus::message::{MatchRule, MessageType};
use dbus::{Message, Path};

const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
/// This program's pairing agent, with no display or keyboard to ask on.
const AGENT: &str = "/sol/agent";
/// How long BlueZ may take to answer a call; pairing takes several seconds.
const CALL: Duration = Duration::from_secs(60);
/// How long a paired pad may advertise without reconnecting before it counts
/// as pressed into pairing mode.
const ADRIFT: Duration = Duration::from_secs(3);

/// What is known of a Bluetooth device.
#[derive(Default)]
struct Device {
    address: String,
    name: String,
    gamepad: bool,
    classic: bool,
    paired: bool,
    connected: bool,
    /// A paired pad seen in discovery but not connected, since when.
    adrift: Option<Instant>,
}

impl Device {
    fn update(&mut self, props: &PropMap) {
        if let Some(v) = props.get("Address").and_then(|v| v.as_str()) {
            self.address = v.to_owned();
        }
        if let Some(v) = props.get("Name").and_then(|v| v.as_str()) {
            self.name = v.to_owned();
        }
        if let Some(v) = props.get("Paired").and_then(|v| v.as_u64()) {
            self.paired = v != 0;
        }
        if let Some(v) = props.get("Connected").and_then(|v| v.as_u64()) {
            self.connected = v != 0;
        }
        // BR/EDR uses Class of Device instead of LE Appearance. Ignore the
        // service and keyboard/pointing flags, keep peripheral major class
        // and joystick/gamepad minor class. An advertised name alone is ambiguous.
        if let Some(class) = props.get("Class").and_then(|v| v.as_u64()) {
            self.classic = true;
            self.gamepad |= matches!(class & 0x1f3c, 0x0504 | 0x0508);
        }
        let appearance = props.get("Appearance").and_then(|v| v.as_u64());
        let icon = props.get("Icon").and_then(|v| v.as_str());
        if matches!(appearance, Some(0x3c3 | 0x3c4)) || icon == Some("input-gaming") {
            self.gamepad = true;
        }
    }

    /// The first discovery report can arrive with InterfacesAdded and be
    /// the only one. Never pair from the initial cache of known devices.
    fn report(&mut self, props: &PropMap) -> bool {
        self.update(props);
        if self.connected {
            self.adrift = None;
        }
        if !self.gamepad || !props.contains_key("RSSI") || self.connected || self.address.is_empty() {
            return false;
        }
        // The stale-key recovery is specific to BLE. A Classic inquiry
        // response is no reason to remove an existing bond.
        if self.paired && !self.classic {
            self.adrift.get_or_insert_with(Instant::now);
        }
        !self.paired
    }
}

/// Registers the pairing agent, BlueZ's until this program leaves the bus. It
/// accepts what a pad asks, as the pad pressed into pairing mode is the
/// player's intent, and rejects a PIN or passkey, which a pad never needs.
fn agent(conn: &Connection) -> Result<(), Box<dyn Error>> {
    let mut calls = MatchRule::new_method_call();
    calls.path = Some(AGENT.into());
    conn.start_receive(
        calls,
        Box::new(|msg, conn| {
            let reply = match msg.member().as_deref() {
                Some("RequestConfirmation" | "RequestAuthorization" | "AuthorizeService" | "Release" | "Cancel") => {
                    msg.method_return()
                }
                _ => msg.error(&"org.bluez.Error.Rejected".into(), c"a pad needs no PIN"),
            };
            let _ = conn.send(reply);
            true
        }),
    );
    let manager = conn.with_proxy(BLUEZ, "/org/bluez", CALL);
    manager.method_call::<(), _, _, _>("org.bluez.AgentManager1", "RegisterAgent", (Path::from(AGENT), "NoInputNoOutput"))?;
    Ok(())
}

/// Disconnects the gamepads connected now.
pub fn off() -> Result<(), Box<dyn Error>> {
    let conn = Connection::new_system()?;
    let root = conn.with_proxy(BLUEZ, "/", CALL);
    let mut off = 0;
    for (path, ifaces) in root.get_managed_objects()? {
        let Some(props) = ifaces.get(DEVICE) else { continue };
        let mut device = Device::default();
        device.update(props);
        if device.gamepad && device.connected {
            let proxy = conn.with_proxy(BLUEZ, path, CALL);
            match proxy.method_call::<(), _, _, _>(DEVICE, "Disconnect", ()) {
                Ok(()) => off += 1,
                Err(e) => eprintln!("sold: {}: {e}", device.address),
            }
        }
    }
    say(&format!("off {off}"));
    Ok(())
}

/// Each connected gamepad's charge, in per cent, by its address.
pub fn battery() -> Result<(), Box<dyn Error>> {
    let conn = Connection::new_system()?;
    let root = conn.with_proxy(BLUEZ, "/", CALL);
    let mut told = 0;
    for (_, ifaces) in root.get_managed_objects()? {
        let (Some(props), Some(battery)) = (ifaces.get(DEVICE), ifaces.get("org.bluez.Battery1")) else { continue };
        let mut device = Device::default();
        device.update(props);
        let percent = battery.get("Percentage").and_then(|v| v.as_u64()).and_then(|p| u8::try_from(p).ok());
        if let (true, true, Some(p)) = (device.gamepad, device.connected, percent) {
            say(&format!("battery {} {p}", device.address.to_lowercase()));
            told += 1;
        }
    }
    if told == 0 {
        say("battery -");
    }
    Ok(())
}

/// The pads connected now, each with its name and battery when it says it, for the web page.
pub fn connected() -> Result<Vec<(String, Option<u8>)>, Box<dyn Error>> {
    let conn = Connection::new_system()?;
    let root = conn.with_proxy(BLUEZ, "/", CALL);
    let mut pads = Vec::new();
    for (_, ifaces) in root.get_managed_objects()? {
        let Some(props) = ifaces.get(DEVICE) else { continue };
        let mut device = Device::default();
        device.update(props);
        if device.gamepad && device.connected {
            let percent = ifaces.get("org.bluez.Battery1").and_then(|b| b.get("Percentage")).and_then(|v| v.as_u64()).and_then(|p| u8::try_from(p).ok());
            pads.push((device.name, percent));
        }
    }
    Ok(pads)
}

fn say(line: &str) {
    println!("{line}");
}

pub fn pair() -> Result<(), Box<dyn Error>> {
    // It searches until stopped: when the frontend that started it goes,
    // crashed or killed, it goes too rather than search on beside the next.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) };
    if unsafe { libc::getppid() } == 1 {
        return Ok(());
    }
    let conn = Connection::new_system()?;
    let root = conn.with_proxy(BLUEZ, "/", CALL);
    let mut devices: HashMap<Path<'static>, Device> = HashMap::new();
    let mut adapter = None;
    for (path, ifaces) in root.get_managed_objects()? {
        if adapter.is_none() && ifaces.contains_key(ADAPTER) {
            adapter = Some(path.clone());
        }
        if let Some(props) = ifaces.get(DEVICE) {
            devices.entry(path).or_default().update(props);
        }
    }
    let adapter = adapter.ok_or("no Bluetooth adapter")?;
    let adapter = conn.with_proxy(BLUEZ, adapter, CALL);
    agent(&conn)?;

    // BlueZ's signals come to the loop below through a channel.
    let (tx, rx) = mpsc::channel::<Message>();
    let mut rule = MatchRule::new();
    rule.msg_type = Some(MessageType::Signal);
    rule.sender = Some(BLUEZ.into());
    conn.add_match_no_cb(&rule.match_str())?;
    conn.start_receive(
        rule,
        Box::new(move |msg, _| {
            let _ = tx.send(msg);
            true
        }),
    );

    let mut filter = PropMap::new();
    filter.insert("Transport".into(), Variant(Box::new("auto".to_owned())));
    adapter.method_call::<(), _, _, _>(ADAPTER, "SetDiscoveryFilter", (filter,))?;
    adapter.method_call::<(), _, _, _>(ADAPTER, "StartDiscovery", ())?;
    say("searching");

    loop {
        conn.process(Duration::from_millis(500))?;
        let mut ready = None;
        while let Ok(msg) = rx.try_recv() {
            let Some(path) = msg.path().map(|p| p.into_static()) else { continue };
            match (msg.interface().as_deref(), msg.member().as_deref()) {
                (Some("org.freedesktop.DBus.ObjectManager"), Some("InterfacesAdded")) => {
                    let Ok((added, ifaces)) = msg.read2::<Path, HashMap<String, PropMap>>() else { continue };
                    if let Some(props) = ifaces.get(DEVICE) {
                        let path = added.into_static();
                        if devices.entry(path.clone()).or_default().report(props) {
                            ready = Some(path);
                        }
                    }
                }
                (Some("org.freedesktop.DBus.Properties"), Some("PropertiesChanged")) => {
                    let Ok((iface, props)) = msg.read2::<String, PropMap>() else { continue };
                    if iface != DEVICE {
                        continue;
                    }
                    let device = devices.entry(path.clone()).or_default();
                    if device.address.is_empty() {
                        // A device the start did not list: its properties in full.
                        let proxy = conn.with_proxy(BLUEZ, path.clone(), CALL);
                        if let Ok(all) = Properties::get_all(&proxy, DEVICE) {
                            device.update(&all);
                        }
                    }
                    if device.report(&props) {
                        ready = Some(path);
                    }
                }
                (Some("org.freedesktop.DBus.ObjectManager"), Some("InterfacesRemoved")) => {
                    let Ok((removed, interfaces)) = msg.read2::<Path, Vec<String>>() else { continue };
                    if interfaces.iter().any(|i| i == DEVICE) {
                        devices.remove(&removed);
                    }
                }
                (Some(DEVICE), Some("Disconnected")) => {
                    // A paired pad whose key no longer works was pressed into
                    // pairing mode: forget it, so discovery finds it anew.
                    let Ok((reason, _)) = msg.read2::<String, String>() else { continue };
                    let Some(device) = devices.get(&path) else { continue };
                    if device.gamepad && !device.classic && device.paired && reason.ends_with("Authentication") {
                        let _ = adapter.method_call::<(), _, _, _>(ADAPTER, "RemoveDevice", (path.clone(),));
                        devices.remove(&path);
                    }
                }
                _ => {}
            }
        }
        let stale: Vec<Path<'static>> = devices
            .iter()
            .filter(|(_, d)| !d.classic && d.adrift.is_some_and(|t| t.elapsed() > ADRIFT))
            .map(|(p, _)| p.clone())
            .collect();
        for path in stale {
            let _ = adapter.method_call::<(), _, _, _>(ADAPTER, "RemoveDevice", (path.clone(),));
            devices.remove(&path);
        }
        if let Some(path) = ready {
            let Some(device) = devices.get_mut(&path) else { continue };
            if device.paired || device.connected {
                continue;
            }
            say(&format!("found {}", device.name));
            let _ = adapter.method_call::<(), _, _, _>(ADAPTER, "StopDiscovery", ());
            say("pairing");
            let proxy: Proxy<&Connection> = conn.with_proxy(BLUEZ, path.clone(), CALL);
            let result = proxy
                .method_call::<(), _, _, _>(DEVICE, "Pair", ())
                .and_then(|()| proxy.set(DEVICE, "Trusted", true))
                .and_then(|()| {
                    // For a Classic controller open its input profile. BLE
                    // controllers reconnect by themselves after bonding.
                    if !device.classic {
                        return Ok(());
                    }
                    match proxy.method_call::<(), _, _, _>(DEVICE, "Connect", ()) {
                        Err(e) if matches!(e.name(), Some("org.bluez.Error.AlreadyConnected" | "org.bluez.Error.InProgress")) => Ok(()),
                        result => result,
                    }
                });
            match result {
                Ok(()) => {
                    say(&format!("paired {}", device.address));
                    return Ok(());
                }
                Err(e) => {
                    say(&format!("failed {}", e.name().unwrap_or("unknown")));
                    // The pad may still be in pairing mode: look for it again.
                    std::thread::sleep(Duration::from_secs(1));
                    adapter.method_call::<(), _, _, _>(ADAPTER, "StartDiscovery", ())?;
                    say("searching");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(class: u32) -> PropMap {
        let mut props = PropMap::new();
        props.insert("Address".into(), Variant(Box::new("AA:BB:CC:DD:EE:FF".to_string())));
        props.insert("RSSI".into(), Variant(Box::new(-45i16)));
        props.insert("Class".into(), Variant(Box::new(class)));
        props
    }

    #[test]
    fn classic_gamepad_can_pair_from_its_first_report() {
        let mut pad = Device::default();
        assert!(pad.report(&report(0x2508)));
        assert!(pad.classic);
        let mut keyboard = report(0x2540);
        keyboard.insert("Name".into(), Variant(Box::new("Wireless Controller".to_string())));
        assert!(!Device::default().report(&keyboard));
        let mut cached = report(0x2508);
        cached.remove("RSSI");
        assert!(!Device::default().report(&cached));
    }

    #[test]
    fn inquiry_does_not_forget_a_bond_or_pair_a_connected_pad() {
        let mut pad = Device { paired: true, ..Default::default() };
        assert!(!pad.report(&report(0x2508)));
        assert!(pad.adrift.is_none());
        let mut connected = Device { connected: true, ..Default::default() };
        assert!(!connected.report(&report(0x2508)));
    }

    #[test]
    fn le_discovery_and_stale_key_recovery_still_work() {
        let mut props = report(0);
        props.remove("Class");
        props.insert("Appearance".into(), Variant(Box::new(0x3c4u16)));
        let mut pad = Device::default();
        assert!(pad.report(&props));
        assert!(!pad.classic);
        pad.paired = true;
        assert!(!pad.report(&props));
        assert!(pad.adrift.is_some());
        props.insert("Connected".into(), Variant(Box::new(true)));
        assert!(!pad.report(&props));
        assert!(pad.adrift.is_none());
    }
}
