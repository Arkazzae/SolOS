//! Sol OS system daemon.
//!
//! On its own it only reports itself in the kernel log, which proves the Rust
//! toolchain end to end.
//! Its commands keep the saves in the cloud (docs/cloud.md):
//!
//!   sold cloud link URL TOKEN | unlink | sync [--after-game] | resolve PATH local|cloud
//!   sold backup [list | restore NAME]
//!   sold time [--dry]
//!
//! join the console to a Wi-Fi network for the frontend (wifi.rs):
//!
//!   sold wifi scan | join SSID [PASSWORD] | forget | status
//!
//! and pair a Bluetooth gamepad for the frontend (pad.rs):
//!
//!   sold pad pair | sold pad off | sold pad battery
//!
//! and serve the web panel on the home network while the frontend's WebUI
//! screen is open (web.rs, mdns.rs), know the card's games from the tables of
//! libretro-database (gamedb.rs) and fetch their box art (covers.rs):
//!
//!   sold web
//!   sold games [find SYS TEXT... | choose SYS STEM NAME|- | forget SYS STEM]
//!   sold covers [boxart | snap | title | logo]...
//!
//! and keep RetroAchievements' sets and send the unlocks the game host
//! queued (ra.rs; the password comes on the input):
//!
//!   sold ra login USER | logout | status | set SYS FILE | fetch | send
//!
//! and offer the games' partition to a computer as a disk over the USB cable
//! (usb.rs):
//!
//!   sold usb disk
//!
//! and turn the TV on, make the console its source, put it to sleep and ask
//! its language over HDMI-CEC (cec.rs):
//!
//!   sold cec status | wake [--input] | standby | lang | follow
//!
//! and put a system update (make update) into the other slot, which
//! sol-reboot "0 tryboot" then starts on trial; the web panel takes one too
//! (update.rs):
//!
//!   sold update FILE
//!   sold slot commit     on a board started by U-Boot, S90slot's: the slot running started
//!
//! and show Sol's logo and loading bar on the handheld's display from the
//! moment init runs until the frontend's first frame (splash.rs):
//!
//!   sold splash
//!
//! and say which profile a run works on (data.rs, docs/ui.md), for scripts and tests: its id and the
//! directory of everything that is its own, one line, a tab apart:
//!
//!   sold user
//!
//! SOL_DATA moves the data partition from /data, for tests on a PC, and SOL_USER takes the place of the
//! console's current profile (/data/user) for one run.

mod backup;
mod cec;
mod cloud;
mod covers;
mod data;
mod gamedb;
mod games;
mod mdns;
mod ntp;
mod pad;
mod ra;
mod serial;
mod splash;
mod ubootenv;
mod update;
mod usb;
mod web;
mod wifi;

use std::fs::OpenOptions;
use std::io::Write;

const USAGE: &str = "usage: sold [cloud link URL TOKEN | cloud unlink | cloud sync [--after-game]
            | cloud resolve PATH local|cloud | backup [list | restore NAME] | time [--dry | restore | save | set SECS]
            | wifi scan | wifi join SSID [PASSWORD] | wifi forget | wifi status | pad pair | pad off | pad battery | web | games
            | games find SYS TEXT... | games choose SYS STEM NAME|- | games forget SYS STEM
            | covers [boxart|snap|title|logo]... | cec status | cec wake [--input] | cec standby | cec lang | cec follow | usb disk | splash
            | update FILE | slot commit | user]";

fn announce() {
    let msg = format!("sold: {} running\n", env!("CARGO_PKG_VERSION"));
    if let Ok(mut kmsg) = OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = kmsg.write_all(msg.as_bytes());
    }
    print!("{msg}");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        [] => {
            announce();
            Ok(())
        }
        ["cloud", "link", url, token] => cloud::link(url, token),
        ["cloud", "unlink"] => cloud::unlink(),
        ["cloud", "sync"] => cloud::sync(false),
        ["cloud", "sync", "--after-game"] => cloud::sync(true),
        ["cloud", "resolve", path, keep @ ("local" | "cloud")] => cloud::resolve(path, keep == "local"),
        ["backup"] => backup::create(),
        ["backup", "list"] => backup::list(),
        ["backup", "restore", name] => backup::restore(name),
        ["time"] => ntp::run(false),
        ["time", "--dry"] => ntp::run(true),
        ["time", "restore"] => ntp::restore(),
        ["time", "save"] => ntp::save(),
        ["time", "set", secs] => secs.parse().map_err(Into::into).and_then(ntp::set_manual),
        ["wifi", "scan"] => wifi::scan(),
        ["wifi", "join", ssid] => wifi::join(ssid, None),
        ["wifi", "join", ssid, pass] => wifi::join(ssid, Some(pass)),
        ["wifi", "forget"] => wifi::forget(),
        ["wifi", "status"] => wifi::status(),
        ["pad", "pair"] => pad::pair(),
        ["pad", "off"] => pad::off(),
        ["pad", "battery"] => pad::battery(),
        ["web"] => web::run(),
        ["games"] => gamedb::run(),
        ["games", "find", sys, ref text @ ..] => gamedb::find(sys, &text.join(" ")),
        ["games", "choose", sys, stem, name] => gamedb::choose(sys, stem, Some(name)),
        ["games", "forget", sys, stem] => gamedb::choose(sys, stem, None),
        ["covers", ref kinds @ ..] => covers::run(kinds),
        ["ra", "login", user] => ra::login(user),
        ["ra", "logout"] => ra::logout(),
        ["ra", "status"] => ra::status(),
        ["ra", "set", sys, file] => ra::set(sys, file),
        ["ra", "fetch"] => ra::fetch(),
        ["ra", "send"] => ra::send(),
        ["cec", "status"] => cec::status(),
        ["cec", "wake"] => cec::wake(false),
        ["cec", "wake", "--input"] => cec::wake(true),
        ["cec", "standby"] => cec::standby(),
        ["cec", "lang"] => cec::lang(),
        ["cec", "follow"] => cec::follow(),
        ["usb", "disk"] => usb::disk(),
        ["splash"] => splash::run(),
        ["slot", "commit"] => update::commit(),
        ["user"] => {
            println!("{}\t{}", data::user(), data::user_dir().display());
            Ok(())
        }
        ["update", file] => std::fs::File::open(file).map_err(Into::into).and_then(|f| update::apply(f, |_| ())).map(|update| {
            println!("updated {}: {}", update.version, update::how_it_starts());
        }),
        _ => Err(USAGE.into()),
    };
    if let Err(e) = result {
        eprintln!("sold: {e}");
        std::process::exit(1);
    }
}
