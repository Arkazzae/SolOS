//! The screens, ported from the mockup one by one (the mockup's own screens): each
//! builds its Tree from the State, as the mockup's html() functions do, and
//! takes the buttons, as its input() functions do. App holds the state, the
//! tree, what moves and the pictures, and is what the frame loop drives.

mod common;
mod game;
pub(crate) mod handheld;
mod home;
mod ingame;
mod keyboard;
pub use ingame::{Corner, SAVED_FOR, UNLOCKED_FOR, quick_saved};
pub(crate) use ingame::corner;
mod library;
mod matching;
mod overclock;
mod party;
pub(crate) mod players;
pub(crate) mod network;
mod settings;
mod setup;
mod sysmenu;

use std::path::{Path, PathBuf};

use crate::batch::Batch;
use crate::images::Images;
use crate::input::Action;
use crate::model::{
    Art, Cec, Later, Modal, NetAsk, OcCmd, OcFail, PROFILES_MAX, Power, Screen, State, TABS, TOAST_CLOSING, TOAST_SHOWN, Tone, UserCmd,
    tr, trf,
};
use crate::store::Store;
use crate::ui::paint::{self, Pictures};
use crate::users;
use crate::ui::wave::Wave;
use crate::batch::Rgba;
use crate::ui::*;
use crate::ui::{self, Content, Motions, Tree, css};

/// What a timed screen does when its time is up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Then {
    /// The boot screen goes on to where it leads (State::after_boot).
    Boot,
    /// The pad has connected.
    Paired,
    /// The console has powered off.
    Off,
    /// The game has loaded: the host takes the display, or its frame stands.
    Launched,
    /// The Wi-Fi network is joined.
    Joined,
    /// The scan counts on, or has counted all.
    Scan,
    Scanned,
}

/// Loads a game (launch): its screen, for as long as loading takes.
pub fn launch(s: &mut State, sys: &'static str, title: &'static str, qr: bool, seed: u8, ms: u32) {
    // On the console, a game whose console the host cannot run yet says so
    // at once, rather than after the loading screen.
    if s.host && s.runs.as_ref().is_some_and(|runs| !runs.iter().any(|c| c == sys)) {
        let name = crate::model::system_by_id(sys).name;
        s.toast(Art::Icon("warn"), &format!("{name}: emulator w drodze"), title, Tone::Accent);
        return;
    }
    s.launch = Some(crate::model::Launch { sys, title, qr, seed, ms, state: None });
    go(s, Screen::Launch);
}

/// Whether Podkręcanie shows: its page (in focus among the categories, or open), or one of its modals.
fn oc_shows(s: &State) -> bool {
    let page = s.screen == Screen::Settings && crate::model::settings(s).get(s.set_idx).is_some_and(|c| c.name == settings::OC);
    page || matches!(s.modal, Some(Modal::OcOn | Modal::OcTest | Modal::OcKeep | Modal::OcFailed | Modal::OcOff))
}

/// Opens a screen, as the mockup's go() does: what its enter() sets, its
/// timer, and the focus back on the screen rather than the tabs.
pub fn go(s: &mut State, screen: Screen) {
    let from = std::mem::replace(&mut s.screen, screen);
    s.shown_for = 0.0;
    s.tabs_focus = false;
    s.in_page = false;
    s.timer = None;
    match screen {
        Screen::Boot => s.timer = Some(if s.first_boot { (2.6, 2.6, Then::Boot) } else { (1.5, 1.5, Then::Boot) }),
        Screen::Pair | Screen::PairDone => s.wrong_btn = None,
        // On the console it moves on when sold has paired the pad (App::pads).
        Screen::PairConnecting if !s.console => s.timer = Some((1.5, 1.5, Then::Paired)),
        Screen::GamesSdOff | Screen::PowerOff => s.timer = Some((2.5, 2.5, Then::Off)),
        Screen::Launch => {
            let secs = s.launch.map_or(1.2, |l| l.ms as f32 / 1000.0);
            s.timer = Some((secs + 0.3, secs + 0.3, Then::Launched));
        }
        Screen::Lang => {
            s.focus = if s.cec_lang { 0 } else { 1 };
            s.setup_step = Some(Screen::Lang);
        }
        Screen::Edges => {
            s.focus = 0;
            s.setup_step = Some(Screen::Edges);
        }
        Screen::EdgesFit => {
            s.cal_draft = s.cal;
            s.setup_step = Some(Screen::Edges);
        }
        Screen::Sleep => s.setup_step = Some(Screen::Sleep),
        Screen::Play => ingame::enter(s),
        Screen::GamesScan => {
            rescan(s);
            s.scan_count = 0;
            let wait = if s.scan_fsck { 1.2 } else { 0.3 };
            s.timer = Some((wait, wait, Then::Scan));
        }
        Screen::Webpanel => {
            // Back where it was opened, not to the Wi-Fi joined on the way.
            if !matches!(from, Screen::Webpanel | Screen::Wifi) {
                s.panel_back = from;
            }
            let panel = s.panel.get_or_insert_with(crate::model::Panel::new);
            // The console's own has its code and address once sold web starts.
            if s.net {
                let ip = s.wifi_ip.clone().unwrap_or_default();
                *panel = crate::model::Panel { code: String::new(), ip, client: String::new(), ..crate::model::Panel::new() };
            }
            if s.wifi_net.is_some() {
                s.wifi = true;
            }
        }
        Screen::CloudLink | Screen::RaLogin => {
            s.wifi = s.wifi_net.is_some();
            s.ra_typing = crate::model::RaTyping::Off;
            // The cloud is linked, and RetroAchievements logged in to, on the console's own web
            // panel, by its code.
            if s.net {
                let ip = s.wifi_ip.clone().unwrap_or_default();
                s.panel = Some(crate::model::Panel { code: String::new(), ip, client: String::new(), ..crate::model::Panel::new() });
            }
        }
        Screen::Games => {
            s.focus = 0;
            if !s.setup_done {
                s.setup_step = Some(Screen::Games);
            }
        }
        _ => {}
    }
}

/// A pairing screen is open: the first run's, or Settings' new pad.
fn pairing_open(s: &State) -> bool {
    matches!(s.screen, Screen::Pair | Screen::PairLost | Screen::PairConnecting)
}


/// The players with pads: their number when more than one, else player 1
/// and the pad's charge.
pub fn players(s: &State) -> String {
    if s.pads > 1 { trf("Gracze: {0}", &[&s.pads.to_string()]) } else { player_one(s) }
}

/// Whether the pad (by its id) chooses the current profile.
pub(crate) fn pad_bound(s: &State, pad: &str) -> bool {
    s.profiles.iter().any(|p| p.id == s.user && p.pads.iter().any(|have| have.eq_ignore_ascii_case(pad)))
}

/// Seconds a paired pad has to come back after the start before the status
/// says there is none: on the Zero 2 W it connects about a second after the
/// first frame.
const PAD_GRACE: f32 = 10.0;

/// Seconds with no button before the menus dim to protect the TV (dims()):
/// black, a small message moving every minute, as the pairing screen's own.
pub const DIM_AFTER: f32 = 5.0 * 60.0;
/// The pairing screen waiting for a pad: its hints after a minute, dimmed
/// after ten (the mockup's pair-minute and pair-10min).
const PAIR_HINTS_AFTER: f32 = 60.0;
const PAIR_DIM_AFTER: f32 = 10.0 * 60.0;
/// The most of one pass of time that counts as idle time and as age of the notifications just after
/// the game host handed the display back: the game's length is neither.
const BACK_PASS: f32 = 2.0;

/// Lets go of the pads connected (sold pad off), off the frame loop.
pub fn pads_off(sold: &std::path::Path) {
    match std::process::Command::new(sold).args(["pad", "off"]).stdout(std::process::Stdio::null()).spawn() {
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(e) => eprintln!("solui: sold pad off: {e}"),
    }
}

/// Player 1 and the pad's charge, when it tells it.
pub fn player_one(s: &State) -> String {
    match players::charge(s, 0) {
        Some(b) => trf("Gracz 1 · bateria {0} %", &[&b.to_string()]),
        None => tr("Gracz 1").into(),
    }
}

/// Each pad's charge as sold read it (sold pad battery), by id; a pad
/// running low says so once as it drops to 15 %, with its player. The
/// status pill shows the lowest.
pub fn charge(s: &mut State, charges: Vec<(String, u8)>) {
    for (id, b) in &charges {
        let was = s.charges.iter().find(|(pad, _)| pad == id).map(|&(_, b)| b);
        let player = s.seats.iter().position(|x| x.as_ref().is_some_and(|x| &x.id == id));
        if let Some(p) = player.filter(|_| s.pad_on && *b <= 15 && was.is_none_or(|w| w > 15)) {
            let left = trf("Gracz {0} · {1} %. Podłącz kabel.", &[&(p + 1).to_string(), &b.to_string()]);
            s.toast(Art::Icon("bat0"), tr("Słaba bateria pada"), &left, Tone::Accent);
        }
    }
    s.battery = charges.iter().map(|&(_, b)| b).min();
    s.charges = charges;
}

/// Asleep (sleepNow): from the Xbox button held, or idle as long as
/// Settings say; waking comes back to this screen.
pub fn sleep_now(s: &mut State) {
    s.dimmed = false;
    s.wake_to = s.screen;
    s.modal = None;
    go(s, Screen::Asleep);
    tv(s, Cec::Standby);
}

/// Woken by the Xbox button (the handheld's power button): the screen slept on, and the TV on again.
pub(crate) fn wake(s: &mut State) {
    s.screen = s.wake_to;
    // The first pad to connect or press now chooses the profile (App::pad_chose).
    s.pad_chooses = true;
    // Awake counts as touched: a pad connecting back wakes it with no press, and the idle
    // time from before would put it straight back to sleep.
    (s.idle, s.dimmed) = (0.0, false);
    tv(s, Cec::Wake { input: false });
    // A TV that did not answer at the start may now (turned on, its CEC on meanwhile).
    if s.console && !s.handheld && !s.cec {
        s.net_asks.push(NetAsk::Cec(Cec::Status));
    }
    // Saves from the other consoles, as after a game (told only when any came).
    if s.net && s.cloud.is_some() && s.wifi_net.is_some() {
        s.net_asks.push(crate::model::NetAsk::Sync { after_game: true });
    }
    // Unlocks still waiting, sent as after a game.
    if s.net && s.ra.is_some() && s.ra_queue > 0 && s.wifi_net.is_some() {
        s.net_asks.push(crate::model::NetAsk::RaSend);
    }
}

/// What the TV is told over HDMI-CEC, on the console with a TV that
/// answers, as Settings › Telewizor say: to sleep with the console; to wake
/// with it, and to show it. None: nothing. The game host's sleep asks too.
pub fn tv_ask(s: &State, ask: Cec) -> Option<Cec> {
    let on = |id| s.setting(id) == Some(1);
    let ask = match ask {
        Cec::Standby if on("tv.sleep") => ask,
        Cec::Wake { .. } if on("tv.wake") => Cec::Wake { input: on("tv.input") },
        _ => return None,
    };
    (s.console && s.cec).then_some(ask)
}

pub(crate) fn tv(s: &mut State, ask: Cec) {
    if let Some(ask) = tv_ask(s, ask) {
        s.net_asks.push(NetAsk::Cec(ask));
    }
}

/// How long idle before sleep (Usypiaj po bezczynności), in seconds; never.
pub(crate) fn sleep_after(s: &State) -> Option<f32> {
    match s.setting("system.sleep")? {
        0 => Some(15.0 * 60.0),
        1 => Some(30.0 * 60.0),
        2 => Some(60.0 * 60.0),
        _ => None,
    }
}

/// The screens sleeping from idle leaves be: those that already show no
/// picture or wait on their own, as the cable's while a computer copies,
/// and the pairing ones: asleep, nothing would look for a pad, and only a
/// pad wakes the console. The game sleeps by the host's own count; its
/// menu, which the host waits on without counting, sleeps here as a held
/// Xbox button sleeps it.
fn sleeps(s: &State) -> bool {
    !matches!(
        s.screen,
        Screen::Asleep | Screen::Off | Screen::PowerOff | Screen::GamesSdOff | Screen::Boot | Screen::Launch | Screen::Play
            | Screen::GamesUsbWait | Screen::GamesUsb | Screen::Pair | Screen::PairLost | Screen::PairConnecting
    )
}

/// The screens that dim when idle: the menus, a game's menu over its frame,
/// the cable's; not those with no picture of their own, the game's, or the
/// pairing ones, which dim their own way (pair_dim).
fn dim_screen(s: &State) -> bool {
    !matches!(
        s.screen,
        Screen::Asleep | Screen::Off | Screen::PowerOff | Screen::GamesSdOff | Screen::Boot | Screen::Launch | Screen::Play
            | Screen::Pair | Screen::PairLost | Screen::PairConnecting
    )
}

/// Whether the screen dims after DIM_AFTER idle: on the console's own run,
/// as it sleeps only there.
fn dims(s: &State) -> bool {
    s.console && dim_screen(s)
}

/// Whether the screen dims now: the TV's after DIM_AFTER idle; a handheld's, to save its battery,
/// as Przygaszaj ekran says (its simulated one too).
fn dims_now(s: &State) -> bool {
    match s.handheld {
        true => dim_screen(s) && handheld::dim_after(s).is_some_and(|after| s.idle >= after),
        false => dims(s) && s.idle >= DIM_AFTER,
    }
}

/// Reads the card's games again, when a console's run has them: the
/// favourites follow their games by file name, as a title may change (the
/// tables naming a game the file did not). Whether it read them.
pub(crate) fn rescan(s: &mut State) -> bool {
    let named: Vec<(&str, &str)> =
        s.favs.iter().filter_map(|&(sys, title)| crate::model::game(sys, title).map(|g| (sys, g.name))).collect();
    // The game whose page is open follows its file too (a game matched by hand gets another title).
    let open = s.game.and_then(|g| crate::model::game(g.sys, g.title).map(|x| (g.sys, x.name)));
    if !crate::games::rescan() {
        return false;
    }
    let titled = |sys: &str, name: &str| {
        let catalog = crate::model::catalog();
        let &(id, games) = catalog.systems.iter().find(|(id, _)| *id == sys)?;
        games.iter().find(|g| g.name == name).map(|g| (id, g.title))
    };
    // A favourite whose game this scan does not see is parked, not dropped: hiding the game, or a
    // games partition that is not there to read, would take its star from the file for good. A
    // parked one is back among the favourites when a scan finds its game.
    let starred = named.iter().map(|&(sys, name)| (sys.to_owned(), name.to_owned()));
    let (mut favs, mut parked) = (Vec::new(), Vec::new());
    for (sys, name) in starred.chain(std::mem::take(&mut s.favs_parked)) {
        match titled(&sys, &name) {
            Some(fav) if !favs.contains(&fav) => favs.push(fav),
            Some(_) => {}
            None if !parked.contains(&(sys.clone(), name.clone())) => parked.push((sys, name)),
            None => {}
        }
    }
    (s.favs, s.favs_parked) = (favs, parked);
    if let Some(open) = open {
        match (titled(open.0, open.1), s.game.as_mut()) {
            (Some((_, title)), Some(g)) => g.title = title,
            // Gone from the card: its page closes.
            (None, Some(g)) => {
                let back = g.back;
                s.game = None;
                if matches!(s.screen, Screen::Game | Screen::Match) {
                    go(s, back);
                }
            }
            _ => {}
        }
    }
    counted(s);
    true
}

/// What the state knows of the card's games after they are read: whether
/// there are any.
pub(crate) fn counted(s: &mut State) {
    s.empty = crate::model::total() == 0;
}

/// The hardware events the mockup's side panel stands in for (EVENTS), by
/// its names: what a pad, a cable or the power does. False for an event the
/// screen does not take, or one not ported.
pub fn event(s: &mut State, name: &str) -> bool {
    let first_run = matches!(s.screen, Screen::Pair | Screen::PairLost);
    match name {
        "pad-pairing" if first_run => {
            s.pair_dim = false;
            go(s, Screen::PairConnecting);
        }
        "pair-fail" if first_run => {
            s.pair_error = true;
            s.pair_dim = false;
        }
        "pair-minute" if first_run => {
            s.pair_hints = true;
            s.pair_dim = false;
        }
        "pair-10min" if first_run => {
            s.pair_dim = true;
            s.dim_pos += 1;
        }
        "usb-in" if matches!(s.screen, Screen::Games | Screen::GamesUsbWait) => go(s, Screen::GamesUsb),
        "usb-eject" | "usb-yank" if s.screen == Screen::GamesUsb => {
            s.scan_fsck = name == "usb-yank";
            go(s, Screen::GamesScan);
        }
        "sd-back" if s.screen == Screen::Off => {
            s.scan_fsck = false;
            s.after_boot = Some(Screen::GamesScan);
            go(s, Screen::Boot);
        }
        "power-cut" => {
            s.in_ram = false;
            s.pair_dim = false;
            s.pad_on = s.paired;
            s.after_boot = Some(match (s.setup_done, s.paired) {
                (true, _) => Screen::Home,
                (false, true) => s.setup_step.unwrap_or(Screen::Lang),
                (false, false) => Screen::Pair,
            });
            go(s, Screen::Boot);
        }
        "pad-off" if matches!(s.modal, Some(Modal::Party(_))) => s.pad_on = false,
        "pad-off" if s.handheld => return false,
        "pad-off" if !matches!(s.screen, Screen::Boot | Screen::Pair | Screen::PairConnecting | Screen::Off) => {
            s.modal = Some(Modal::PadOff);
            s.pad_on = false;
        }
        "pad-back" if s.modal == Some(Modal::PadOff) || s.screen == Screen::PairLost => {
            (s.modal, s.dimmed, s.idle) = (None, false, 0.0);
            s.pad_on = true;
            if s.screen == Screen::PairLost {
                s.lost = false;
                go(s, Screen::Home);
            }
            let player = player_one(s);
            s.toast(Art::Icon("pad"), tr("Pad połączony"), &player, Tone::Plain);
        }
        // Five minutes with no button (passed() on the console): the screen dims.
        "idle-dim" if dim_screen(s) => {
            (s.dimmed, s.idle) = (true, s.idle.max(DIM_AFTER));
            s.dim_pos += 1;
        }
        "low-battery" if s.screen == Screen::Home => {
            s.battery = Some(10);
            s.toast(Art::Icon("bat0"), tr("Słaba bateria pada"), tr("Gracz 1 · 10 %. Podłącz kabel."), Tone::Accent);
        }
        "wifi-on" if s.screen == Screen::Home => {
            s.wifi = true;
            s.toast(Art::Icon("wifi"), tr("Wi-Fi włączone"), tr("Pobieram okładki, potem się wyłączy"), Tone::Plain);
            s.later.push((6.0, Later::WifiOff));
        }
        "cloud-sync" if s.cloud.is_some() || s.ra_queue > 0 => cloud_sync(s),
        "save-conflict" if s.cloud.is_some() && s.screen == Screen::Game => {
            s.modal = Some(Modal::SaveConflict);
            s.focus = 0;
        }
        "ra-unlock" => return game::ra_unlock(s),
        "cold-no-pad" => {
            s.in_ram = false;
            (s.pad_on, s.lost) = (s.handheld, !s.handheld);
            s.after_boot = Some(if s.handheld {
                if s.setup_done { Screen::Home } else { Screen::Lang }
            } else { Screen::PairLost });
            go(s, Screen::Boot);
        }
        _ => return network::event(s, name),
    }
    true
}

/// Leaving a game: Wi-Fi for a moment, the saves and the unlocks waiting
/// sent (EVENTS["cloud-sync"]).
pub fn cloud_sync(s: &mut State) {
    s.wifi = true;
    let cheevos = trf("osiągnięcia ({0})", &[&s.ra_queue.to_string()]);
    let what: Vec<String> = [s.cloud.as_ref().map(|_| tr("zapisy").to_owned()), (s.ra_queue > 0).then_some(cheevos)]
        .into_iter()
        .flatten()
        .collect();
    s.toast(Art::Icon("wifi"), tr("Wi-Fi na chwilę"), &trf("Wysyłka: {0}", &[&what.join(tr(" i "))]), Tone::Plain);
    s.later.push((3.5, Later::Sent));
}

/// What happens when a background event's time comes.
fn later(s: &mut State, what: Later) {
    match what {
        Later::WifiOff => {
            s.wifi = false;
            s.toast(Art::Icon("wifiOff"), tr("Wi-Fi wyłączone"), tr("Pobrano 150 okładek"), Tone::Plain);
        }
        Later::Sent => {
            s.wifi = false;
            s.ra_queue = 0;
            match s.cloud.clone() {
                Some(name) => {
                    s.saves_waiting = 0;
                    s.toast(Art::Icon("cloud"), tr("Zapisy w chmurze"), &trf("{0} · Wi-Fi wyłączone", &[&name]), Tone::Plain);
                }
                None => s.toast(Art::Icon("cloud"), tr("Osiągnięcia wysłane"), tr("Wi-Fi wyłączone"), Tone::Plain),
            }
        }
        Later::Upload => network::upload_step(s),
        Later::Rescan if s.screen == Screen::Wifi && s.wifi_scan => s.net_asks.push(crate::model::NetAsk::Scan),
        Later::Rescan => {}
        Later::Status => s.net_asks.push(crate::model::NetAsk::Status),
        Later::Found => {
            let found = match (&s.matching, s.game) {
                (Some(m), Some(g)) => crate::model::match_find(g.sys, &m.q),
                _ => Vec::new(),
            };
            matching::found(s, Ok(found));
        }
        Later::Covered => {
            s.wifi = false;
            s.toast(Art::Icon("download"), tr("Pobrano okładki: 142"), tr("8 bez okładki w libretro"), Tone::Plain);
        }
    }
}

/// The "searching" dots step on this screen: waiting for a pad, a computer,
/// a browser or a phone.
fn seeking(s: &State) -> bool {
    let net = s.wifi_net.is_some();
    match s.screen {
        Screen::Pair | Screen::PairLost => !s.pair_dim && !s.pair_error,
        Screen::GamesUsbWait => true,
        Screen::Wifi => s.wifi_step == crate::model::WifiStep::List && s.wifi_scan,
        Screen::Match => s.matching.as_ref().is_some_and(|m| m.step == crate::model::MatchStep::Seek),
        Screen::Webpanel => net && s.panel.as_ref().is_some_and(|p| p.state == crate::model::PanelState::Wait),
        Screen::CloudLink | Screen::RaLogin => net,
        _ => false,
    }
}

/// A screen as far as its boxes go: Biblioteka's consoles and an entry's
/// games are two.
type View = (Screen, bool);

fn view_of(s: &State) -> View {
    (s.screen, s.screen == Screen::Library && s.lib_games)
}

/// The views whose trees are kept besides the one shown: a few hundred boxes,
/// some 0.7 MB, each.
const VIEWS: usize = 4;

pub struct App {
    pub state: State,
    /// Screens that move on by themselves do; off while comparing with the
    /// mockup, whose shots stand still.
    pub timers: bool,
    tree: Tree,
    /// The view the tree shows, and the trees of the views shown before it,
    /// the latest last, as they were laid out: back on one, only what
    /// changed since is laid out again, not a whole screen (on the Pi, 7 ms
    /// for Biblioteka's).
    view: View,
    views: Vec<(View, Tree)>,
    /// The tree the next rebuild builds into, empty, with its room kept.
    spare: Tree,
    motions: Motions,
    pictures: Pictures,
    wave: Wave,
    /// The settings' file on the card, in the console's own run only.
    store: Option<Store>,
    /// The console's Wi-Fi, in its own run only, and whether its web panel
    /// should be running (the WebUI or the cloud's screen open, with a
    /// network).
    net: Option<crate::net::Net>,
    serving: bool,
    /// sold usb disk runs.
    disking: bool,
    /// The pads counted last (pads_now), since when the console sleeps, and
    /// since the start with no pad yet (PAD_GRACE).
    pads_seen: Option<usize>,
    pads_grace: Option<std::time::Instant>,
    asleep_at: Option<std::time::Instant>,
    /// Seconds until the pad's charge is read again, and the network's link.
    charge_in: f32,
    link_in: f32,
    /// sold, in the console's own run, and `sold pad pair` while a pairing
    /// screen is open.
    sold: Option<std::path::PathBuf>,
    pairing: Option<crate::pads::Pairing>,
    /// `sold cec follow` started, once a TV answered (App::follow_tv).
    tv_followed: bool,
    /// The card's mark of a resolution being tried (/data/resolution.try),
    /// and whether it is there now (State::res_try).
    res_mark: Option<std::path::PathBuf>,
    res_marked: bool,
    /// What the last rebuild took: keeping the settings, building the tree,
    /// laying it out, the rest (motions, pictures asked for).
    pub rebuilt: [std::time::Duration; 4],
    /// A handheld's own hardware (use_device), simulated where there is none: what it was set to
    /// last (App::hardware), the colour of the console its lights show, the seconds until its
    /// battery is read again, and since when it is awake after a suspend.
    hw: Option<crate::handheld::Hardware>,
    hw_set: Option<HwSet>,
    hue: [u8; 3],
    cell_in: f32,
    suspended: bool,
    woke: Option<std::time::Instant>,
    /// Podkręcanie on a console whose board offers an overclock (App::overclock): the data directory
    /// its trial's mark and log go in, the stability test running, the seconds until the sensors are
    /// read again, and whether sol-oc was asked what oc.txt keeps.
    oc_data: Option<PathBuf>,
    oc_test: Option<crate::overclock::Test>,
    oc_in: f32,
    oc_asked: bool,
    /// The game host has just given the display back (menu, played): the next pass of time is
    /// whatever the loop reports, of which the idle and notification clocks take a few seconds at most.
    back_from_host: bool,
    /// The console's data directory (use_console), where the profiles are, and the saves the games
    /// module reads: those it was given (use_saves; they stay through a switch of profile), else the
    /// current profile's.
    data: Option<PathBuf>,
    saves: Option<PathBuf>,
    saves_given: bool,
    /// A switch to this profile waits for the game in the host to end (switch_user).
    pending_user: Option<u32>,
}

/// What a handheld's hardware was set to: brightness, screen on, volume, lights.
#[derive(Clone, Copy, PartialEq)]
struct HwSet {
    brightness: u8,
    screen: bool,
    volume: u8,
    lights: crate::handheld::Lights,
}

/// Who is logged in to RetroAchievements and their points, and how many of their unlocks wait to be
/// sent, from sold ra's files (sold/src/ra.rs, cheevos::queue).
fn ra_account(dir: &std::path::Path) -> (Option<(String, u32)>, usize) {
    let account = std::fs::read_to_string(dir.join("account")).unwrap_or_default();
    let Some(user) = account.split('\t').next().map(str::trim).filter(|u| !u.is_empty() && account.contains('\t')) else {
        return (None, 0);
    };
    let points = std::fs::read_to_string(dir.join("points")).ok().and_then(|p| p.trim().parse().ok()).unwrap_or(0);
    let queue = std::fs::read_to_string(dir.join("queue")).unwrap_or_default();
    let waiting = queue.lines().filter(|l| l.split('\t').next() == Some(user)).count();
    (Some((user.to_owned(), points)), waiting)
}

impl App {
    /// Starts at rest on the state's screen; its pictures start loading.
    pub fn new(assets: &Path, state: State) -> App {
        let mut app = App {
            view: view_of(&state),
            state,
            timers: true,
            tree: Tree::new(),
            views: Vec::new(),
            spare: Tree::new(),
            motions: Motions::default(),
            pictures: Pictures::new(assets),
            wave: Wave::default(),
            store: None,
            net: None,
            serving: false,
            disking: false,
            pads_seen: None,
            pads_grace: None,
            asleep_at: None,
            charge_in: 0.0,
            link_in: 30.0,
            sold: None,
            pairing: None,
            tv_followed: false,
            res_mark: None,
            res_marked: false,
            rebuilt: [std::time::Duration::ZERO; 4],
            hw: None,
            hw_set: None,
            hue: [0xff, 0x7a, 0x45],
            cell_in: 0.0,
            suspended: false,
            woke: None,
            oc_data: None,
            oc_test: None,
            oc_in: 0.0,
            oc_asked: false,
            back_from_host: false,
            data: None,
            saves: None,
            saves_given: false,
            pending_user: None,
        };
        app.rebuild();
        while app.motions.step(10.0) {}
        app
    }

    /// The machine it runs on (device.rs): on a handheld, its own settings, pad, battery and
    /// hardware, simulated where there is none. Before keep_settings, which reads the card's.
    pub fn use_device(&mut self, device: &crate::device::Device) {
        // A machine that offers no overclock leaves the mockup's state as it is (oc=1300 shows Podkręcanie).
        if device.oc_mhz > 0 {
            self.state.oc.offer = device.oc_mhz;
        }
        if !device.handheld() {
            return;
        }
        let s = &mut self.state;
        s.use_handheld();
        (s.paired, s.pad_on) = (true, true);
        let hw = if device.simulated { crate::handheld::Hardware::sim() } else { crate::handheld::Hardware::open() };
        hw.motor(false);
        s.cell = hw.battery();
        self.hw = Some(hw);
        self.rebuild();
    }

    /// The handheld's hardware, simulated or not.
    pub fn hardware_of(&self) -> Option<&crate::handheld::Hardware> {
        self.hw.as_ref()
    }

    /// The game host owned the hardware and settings file. Read its changes before rebuilding the
    /// menu and invalidate cached writes, since the host may have restored hardware after suspend.
    pub fn reload_handheld(&mut self) {
        if self.hw.is_none() { return; }
        if let Some(store) = &mut self.store
            && let Err(e) = store.reload(&mut self.state)
        { eprintln!("solui: reload handheld settings: {e}"); }
        if let Some(b) = self.hw.as_ref().and_then(|h| h.battery()) {
            handheld::battery(&mut self.state, b);
        }
        if let Some(hw) = &self.hw { hw.motor(false); }
        self.hw_set = None;
        self.cell_in = 30.0;
    }

    /// Sets a handheld's hardware as the state wants it, where that changed: the screen's
    /// brightness (dark asleep, least while dimmed), the volume, and the stick lights in the colour
    /// of the console in view.
    fn hardware(&mut self) {
        let Some(hw) = &self.hw else { return };
        let s = &self.state;
        let want = HwSet {
            brightness: handheld::brightness(s),
            screen: s.screen != Screen::Asleep,
            volume: handheld::volume(s),
            lights: handheld::lights(s, self.hue),
        };
        let was = self.hw_set.replace(want);
        if was.is_none_or(|w| w.screen != want.screen || w.brightness != want.brightness) {
            hw.screen(want.screen, want.brightness);
        }
        if was.is_none_or(|w| w.volume != want.volume) {
            hw.set_volume(want.volume);
        }
        if was.is_none_or(|w| w.lights != want.lights) {
            hw.set_lights(want.lights);
        }
    }

    /// Asleep on a handheld: dark, its lights off, then suspended until its power button wakes it,
    /// back on the screen it slept on. A simulated one waits for the power button.
    fn suspend(&mut self) -> bool {
        let asleep = self.state.screen == Screen::Asleep;
        if !asleep || self.suspended || self.hw.is_none() {
            self.suspended &= asleep;
            return false;
        }
        self.suspended = true;
        self.hardware();
        let hw = self.hw.as_ref().unwrap();
        if hw.simulated().is_some() {
            return true;
        }
        if let Err(e) = hw.suspend() {
            eprintln!("solui: suspend: {e}");
            return true;
        }
        // Woken: the power button's press that woke it comes in as one, which must not put it
        // straight back to sleep (App::input).
        wake(&mut self.state);
        (self.suspended, self.woke, self.cell_in) = (false, Some(std::time::Instant::now()), 0.0);
        self.rebuild();
        true
    }

    /// Keeps the settings in the data directory (the console's /data) from
    /// now on, after reading what it holds: for the console's own run, never
    /// for the comparisons with the mockup or the window on a PC.
    pub fn keep_settings(&mut self, dir: &Path) {
        self.store = Some(Store::open(dir, &mut self.state));
        // Started again in a resolution just switched to: keep it, or the one before comes back.
        let mark = dir.join("resolution.try");
        self.res_marked = mark.exists();
        if self.res_marked {
            let s = &mut self.state;
            (s.res_try, s.res_left, s.modal, s.focus) = (true, Some(crate::model::RES_KEEP), Some(Modal::ResKeep), 0);
        }
        self.res_mark = Some(mark);
        self.rebuild();
    }

    /// Runs games in the game host from now on (the console's own run).
    pub fn use_host(&mut self, runs: Option<Vec<String>>) {
        self.state.host = true;
        self.state.runs = runs;
        counted(&mut self.state);
    }

    /// Joins networks through sold from now on (the console's own run), and
    /// asks it whether one is joined already.
    pub fn use_net(&mut self, sold: &Path) {
        self.net = Some(crate::net::Net::new(sold));
        self.sold = Some(sold.to_owned());
        let s = &mut self.state;
        (s.net, s.wifi_net) = (true, None);
        s.net_asks.push(crate::model::NetAsk::Status);
        // The card's games by the console's tables, now and after each scan.
        s.net_asks.push(crate::model::NetAsk::Games);
        if !s.handheld {
            s.net_asks.push(crate::model::NetAsk::Cec(crate::model::Cec::Status));
        }
        self.passed(0.0);
    }

    /// The game the screens ask to run, for the frame loop to hand the
    /// display to the game host.
    pub fn take_play(&mut self) -> Option<crate::model::Play> {
        self.state.play.take()
    }

    /// The game has ended: back to Start, with a word when it did not run,
    /// or that Quick Resume kept it when its menu ended it.
    pub fn played(&mut self, game: &crate::model::Play, ran: bool) {
        // Its saves and play time as the host left them, and it first on Start.
        crate::games::played();
        self.back_from_host = true;
        let s = &mut self.state;
        s.saves.remove(&(game.sys, game.title));
        s.history = !crate::model::recent().is_empty();
        (s.home_row, s.home_idx) = (0, 0);
        let at = s.playing.take().map(|p| p.at);
        s.modal = None;
        (s.idle, s.dimmed) = (0.0, false);
        go(s, Screen::Home);
        if !ran {
            s.toast(Art::Icon("warn"), tr("Gra się nie uruchomiła"), game.title, Tone::Danger);
        } else if std::mem::take(&mut s.left_game) {
            let sub = format!("{} · {}", game.title, trf("Grano {0}", &[&at.unwrap_or_default()]));
            let title = tr(if game.quick_resume { "Quick Resume zapisany" } else { "Gra zakończona" });
            s.toast(Art::Game(game.sys, game.title), title, &sub, Tone::Plain);
        }
        // The new saves to the cloud, unless saves.upload says only by hand (sold reads it).
        if ran && s.net && s.cloud.is_some() && s.wifi_net.is_some() {
            s.net_asks.push(crate::model::NetAsk::Sync { after_game: true });
        }
        // The achievements the game unlocked sent with them; without a network, counted as waiting.
        if ran && s.net && s.ra.is_some() {
            let ask = if s.wifi_net.is_some() { crate::model::NetAsk::RaSend } else { crate::model::NetAsk::RaStatus };
            s.net_asks.push(ask);
        }
        // A switch of profile that waited for the game to end (switch_user), or the list the system
        // menu's Profil row opens.
        if let Some(id) = self.pending_user.take() {
            self.switch_user(id);
        }
        if std::mem::take(&mut self.state.profiles_next) {
            let at = self.state.profiles.iter().position(|p| p.id == self.state.user).unwrap_or(0);
            network::back_to_settings(&mut self.state, settings::PROFILES, at);
        }
        self.rebuild();
    }

    /// The console's own run: its version, and its accounts as the data
    /// partition has them rather than the mockup's (the cloud linked or not,
    /// RetroAchievements logged in to or not and its unlocks waiting, sold
    /// ra's files; no saves known to wait).
    pub fn use_console(&mut self, data: &Path) {
        let s = &mut self.state;
        s.version = std::fs::read_to_string("/etc/sol-version").ok().and_then(|v| v.lines().next().map(String::from));
        let cloud = std::fs::read_to_string(data.join("cloud/config")).unwrap_or_default();
        let linked = cloud.lines().any(|l| l.strip_prefix("url=").is_some_and(|u| !u.trim().is_empty()));
        s.cloud = linked.then(|| "Cloudflare".into());
        // The profile's own: its account and the unlocks waiting (the cached sets are the console's).
        let user = users::open(data);
        (s.user, s.profiles) = (user, users::list(data));
        s.pad_chooses = true;
        (s.ra, s.ra_queue) = ra_account(&users::dir(data, user).join("ra"));
        self.data = Some(data.to_owned());
        s.saves_waiting = 0;
        s.console = true;
        // No TV to control until sold cec status finds one that answers, no
        // charge until the pad's is read.
        s.cec = false;
        s.battery = None;
        (s.seats, s.charges) = (Default::default(), Vec::new());
        // The card as a USB drive where the port can be a USB device (sold usb
        // disk); else games come on the card or through the WebUI.
        s.usb_disk = std::fs::read_dir("/sys/class/udc").is_ok_and(|mut d| d.next().is_some());
        // Box art where the card has it (games.rs); the drawn covers elsewhere.
        s.covers = true;
        crate::games::use_hidden(&data.join("hidden"));
        if s.oc.offer > 0 {
            self.oc_data = Some(data.to_owned());
            self.trial_start();
        }
        self.rebuild();
    }

    /// A start made to try an overclock (sol-oc try left its mark): at that clock, its stability test
    /// starts; at the board's own, the trial start hung or was reset, which is said, and logged.
    fn trial_start(&mut self) {
        let Some(data) = self.oc_data.clone() else { return };
        let Some(mhz) = crate::overclock::trial(&data) else { return };
        let now = crate::overclock::read(Path::new("/"));
        let s = &mut self.state;
        (s.oc.mhz, s.oc.temp, s.oc.mv, s.oc.low_power) = (now.mhz, now.temp, now.mv, now.low_power);
        if now.mhz >= mhz {
            // A trial is not kept in oc.txt (sol-oc try is asked only then): no need to ask sol-oc at the start.
            (s.oc.kept, s.oc.test_left, s.oc.peak, s.oc.fail) = (Some(0), Some(crate::model::OC_TEST), now.temp.unwrap_or(0.0), None);
            (s.modal, s.focus) = (Some(Modal::OcTest), 0);
            let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
            self.oc_test = Some(crate::overclock::Test::start(cores, crate::overclock::TEST_WORDS));
            eprintln!("solui: trial start at {mhz} MHz, testing on {cores} cores");
        } else {
            crate::overclock::end_trial(&data);
            crate::overclock::log(&data, &format!("{mhz} MHz: did not come back, started again at {} MHz", now.mhz));
            (s.oc.fail, s.modal, s.focus) = (Some(OcFail::Start), Some(Modal::OcFailed), 0);
        }
    }

    /// Podkręcanie's time passing: its sensors read while it shows (and sol-oc asked what oc.txt keeps,
    /// once), the stability test watched until it passes or fails, and what it asked done. True when
    /// what it shows changed. Outside the console's own run (the mockup's, a PC's) the same with no
    /// board: a trial runs its minute at once, its test in the clock alone.
    fn overclock(&mut self, secs: f32) -> bool {
        let s = &mut self.state;
        if s.oc.offer == 0 {
            return false;
        }
        let mut changed = false;
        let shows = oc_shows(s) || self.oc_test.is_some();
        if let Some(data) = self.oc_data.clone() {
            if shows && !self.oc_asked && self.oc_test.is_none() {
                self.oc_asked = true;
                s.oc.kept = crate::overclock::kept();
                changed = true;
            }
            self.oc_in -= secs;
            if shows && self.oc_in <= 0.0 {
                self.oc_in = 1.0;
                let now = crate::overclock::read(Path::new("/"));
                let read = (now.mhz, now.temp, now.mv, now.low_power);
                changed |= read != (s.oc.mhz, s.oc.temp, s.oc.mv, s.oc.low_power);
                (s.oc.mhz, s.oc.temp, s.oc.mv, s.oc.low_power) = read;
            }
            let fail = match &self.oc_test {
                Some(test) if test.wrong() => Some(OcFail::Wrong),
                Some(_) if s.oc.low_power => Some(OcFail::Power),
                Some(_) if s.oc.temp.is_some_and(|t| t >= crate::model::OC_HOT) => Some(OcFail::Heat),
                _ => None,
            };
            if let Some(test) = &self.oc_test {
                s.oc.peak = s.oc.peak.max(s.oc.temp.unwrap_or(0.0));
                let left = s.oc.test_left.unwrap_or(0.0) - secs;
                changed |= left.ceil() < s.oc.test_left.unwrap_or(0.0).ceil();
                s.oc.test_left = Some(left);
                if fail.is_some() || left <= 0.0 {
                    let rounds = test.rounds();
                    if let Some(test) = self.oc_test.take() {
                        test.stop();
                    }
                    crate::overclock::end_trial(&data);
                    let why = match fail {
                        Some(OcFail::Wrong) => "a wrong result",
                        Some(OcFail::Power) => "the supply's voltage too low",
                        Some(_) => "as hot as the firmware allows",
                        None => "passed",
                    };
                    let mv = s.oc.mv.map_or_else(|| "?".into(), |v| v.to_string());
                    let line = format!("{} MHz: {why}, {rounds} rounds, peak {} °C, core {mv} mV", s.oc.mhz, s.oc.peak.round());
                    crate::overclock::log(&data, &line);
                    eprintln!("solui: overclock test: {line}");
                    s.oc.test_left = None;
                    s.oc.fail = fail;
                    (s.modal, s.focus) = (Some(if fail.is_some() { Modal::OcFailed } else { Modal::OcKeep }), 0);
                    changed = true;
                } else if s.modal.is_none() && !pairing_open(s) && s.screen != Screen::PairLost {
                    // Its modal back over whatever closed it (a pad lost and back).
                    s.modal = Some(Modal::OcTest);
                    changed = true;
                }
            }
        } else if let Some(left) = s.oc.test_left {
            // The mockup's trial: the minute at once, passed.
            s.oc.test_left = Some(left - secs).filter(|&l| l > 0.0);
            if s.oc.test_left.is_none() {
                (s.oc.peak, s.modal, s.focus) = (s.oc.temp.unwrap_or(58.0), Some(Modal::OcKeep), 0);
            }
            changed = true;
        }
        if let Some(cmd) = s.oc.cmd.take() {
            changed = true;
            let console = self.oc_data.is_some();
            let failed = |s: &mut State, e: String| s.toast(Art::Icon("warn"), tr("Podkręcanie nie działa"), &e, crate::model::Tone::Danger);
            match cmd {
                OcCmd::Try if console => match crate::overclock::sol_oc("try") {
                    Ok(_) => {
                        go(s, Screen::Boot);
                        s.power = Some(Power::TryBoot);
                    }
                    Err(e) => failed(s, e),
                },
                OcCmd::Try => {
                    (s.oc.mhz, s.oc.kept, s.oc.test_left, s.modal, s.focus) = (s.oc.offer, Some(0), Some(crate::model::OC_TEST), Some(Modal::OcTest), 0);
                }
                OcCmd::Keep => match if console { crate::overclock::sol_oc("keep") } else { Ok(String::new()) } {
                    Ok(_) => {
                        s.oc.kept = Some(s.oc.offer);
                        let sub = tr("Od teraz przy każdym uruchomieniu");
                        s.toast(Art::Icon("bolt"), &trf("Procesor zostaje na {0}", &[&crate::model::ghz(s.oc.offer)]), sub, crate::model::Tone::Accent);
                    }
                    Err(e) => failed(s, e),
                },
                OcCmd::Off => match if console { crate::overclock::sol_oc("off") } else { Ok(String::new()) } {
                    Ok(_) if console => {
                        s.oc.kept = Some(0);
                        go(s, Screen::Boot);
                        s.power = Some(Power::Reboot);
                    }
                    Ok(_) => (s.oc.mhz, s.oc.kept) = (crate::model::OWN_MHZ, Some(0)),
                    Err(e) => failed(s, e),
                },
                // The trial over, at the board's own clock: the tryboot flag is gone, so a start reads config.txt.
                OcCmd::Stop | OcCmd::Restart => {
                    if let Some(test) = self.oc_test.take() {
                        test.stop();
                    }
                    if let Some(data) = &self.oc_data {
                        crate::overclock::end_trial(data);
                        if cmd == OcCmd::Stop {
                            crate::overclock::log(data, &format!("{} MHz: test stopped", s.oc.mhz));
                        }
                    }
                    (s.oc.test_left, s.oc.fail, s.modal) = (None, None, None);
                    if console {
                        go(s, Screen::Boot);
                        s.power = Some(Power::Reboot);
                    } else {
                        s.oc.mhz = crate::model::OWN_MHZ;
                    }
                }
            }
        }
        changed
    }

    /// The games played, from the game host's saves under root (SOLHOST_SAVES, which tests and a
    /// run by hand set): Start shows them, and a game's page its saves. They stay these through a
    /// switch of profile.
    pub fn use_saves(&mut self, root: &Path) {
        (self.saves, self.saves_given) = (Some(root.to_owned()), true);
        crate::games::use_saves(root);
        self.state.history = !crate::model::recent().is_empty();
        self.rebuild();
    }

    /// The same from the current profile's saves (/data/users/<id>/saves, docs/ui.md), which a
    /// switch of profile changes. After use_console.
    pub fn use_profile_saves(&mut self) {
        let Some(data) = self.data.clone() else { return };
        let root = users::saves(&data, self.state.user);
        (self.saves, self.saves_given) = (Some(root.clone()), false);
        crate::games::use_saves(&root);
        self.state.history = !crate::model::recent().is_empty();
        self.rebuild();
    }

    /// The profiles in a data directory shown, with nothing else of the console's own run (use_console):
    /// Settings' section, the system menu's row and Start's name, for pictures of them (solui --headless
    /// --profiles). Nothing is switched or kept from here: the app does not own the directory.
    pub fn use_profiles(&mut self, data: &Path) {
        let user = users::open(data);
        (self.state.user, self.state.profiles) = (user, users::list(data));
        self.rebuild();
    }

    /// Where the game host is to keep the saves of the game it runs now (SOLHOST_SAVES): the
    /// current profile's, or what use_saves was given.
    pub fn saves_root(&self) -> Option<PathBuf> {
        self.saves.clone().or_else(|| self.data.as_ref().map(|data| users::saves(data, self.state.user)))
    }

    /// Goes on to another profile (docs/ui.md), only on the console's own run and with no
    /// game loaded: /data/user names it, and what is one person's is read again (the favourites, the
    /// RetroAchievements account, what the catalog shows from the saves), and Start is shown.
    /// Whether it did, or will: a game waiting in the host is left first, with its Quick Resume, as
    /// Start in the system menu leaves it, and the switch comes when it has ended (played). The profile
    /// it leaves has its favourites written first.
    pub fn switch_user(&mut self, id: u32) -> bool {
        let Some(data) = self.data.clone() else { return false };
        let s = &self.state;
        let starting = s.play.is_some() || matches!(s.screen, Screen::Launch | Screen::Play);
        if starting || id == s.user || !users::ids(&data).contains(&id) {
            return false;
        }
        if let Some(game) = s.playing.clone() {
            if !s.host {
                return false;
            }
            self.pending_user = Some(id);
            ingame::leave(&mut self.state, &game);
            self.rebuild();
            return true;
        }
        if let Err(e) = users::set_current(&data, id) {
            eprintln!("solui: {}: {e}", data.join("user").display());
            return false;
        }
        self.enter_user(&data, id, true);
        true
    }

    /// Whether a game is loaded: waiting in the host, or about to run.
    fn game_loaded(&self) -> bool {
        let s = &self.state;
        s.playing.is_some() || s.play.is_some() || matches!(s.screen, Screen::Launch | Screen::Play)
    }

    /// Everything of the person that the console shows, read again for the profile that is the
    /// current one now (the files already say so), and Start if `home`, unless the console is only
    /// starting or asleep.
    fn enter_user(&mut self, data: &Path, id: u32, home: bool) {
        if let Some(store) = &mut self.store {
            store.switch_user(data, id, &mut self.state);
        }
        let s = &mut self.state;
        s.user = id;
        s.profiles = users::list(data);
        (s.ra, s.ra_queue) = ra_account(&users::dir(data, id).join("ra"));
        // What the screens hold of the other's saves and sets, and of a game that was open.
        s.saves.clear();
        s.ra_sets.clear();
        (s.synced, s.saves_waiting, s.game, s.matching) = (None, 0, None, None);
        (s.ra_no_set, s.ra_unfetched, s.ra_told, s.ra_from_game) = (false, false, false, false);
        s.conflict.clear();
        s.net_asks.retain(|ask| !ask.personal());
        (s.home_row, s.home_idx, s.in_ram) = (0, 0, false);
        // The catalog's last played, Quick Resume pictures, play time and journal, from the new saves.
        if self.saves.is_some() {
            if !self.saves_given {
                let root = users::saves(data, id);
                crate::games::use_saves(&root);
                self.saves = Some(root);
            } else {
                crate::games::played();
            }
        }
        self.state.history = !crate::model::recent().is_empty();
        self.forget_asks();
        if home && !matches!(self.state.screen, Screen::Boot | Screen::Asleep | Screen::Off | Screen::PowerOff) {
            go(&mut self.state, Screen::Home);
        }
        self.rebuild();
    }

    /// What sold's commands answer from now on is for the profile now current: the answers of those
    /// started for the one before are not heard. They run on (sold works for the profile it began
    /// for, so a sync goes on for that person), but into a channel nobody reads; the console's own
    /// questions (the network, the TV, the card's games) are asked again on a new one.
    fn forget_asks(&mut self) {
        let (Some(sold), Some(mut old)) = (self.sold.clone(), self.net.take()) else { return };
        old.stop();
        old.stop_disk();
        self.net = Some(crate::net::Net::new(&sold));
        (self.serving, self.disking) = (false, false);
        let s = &mut self.state;
        s.net_asks.extend([NetAsk::Status, NetAsk::Games]);
        if !s.handheld {
            s.net_asks.push(NetAsk::Cec(Cec::Status));
        }
    }

    /// What Settings › Profile asked of the profiles on the card since the last look, done; a profile
    /// that cannot be written says so. True when what the screens show changed.
    fn user_cmd(&mut self) -> bool {
        let Some(cmd) = self.state.user_cmd.take() else { return false };
        let Some(data) = self.data.clone() else { return false };
        let user = self.state.user;
        let done = match cmd {
            UserCmd::Switch(id) => return self.switch_user(id),
            UserCmd::Add(_) | UserCmd::Remove if self.game_loaded() => return false,
            UserCmd::Add(_) if self.state.profiles.len() >= PROFILES_MAX => return false,
            UserCmd::Add(name) => self.add_user(&data, &name),
            UserCmd::Remove => self.remove_user(&data),
            UserCmd::Rename(name) => users::rename(&data, user, &name),
            UserCmd::Bind(pad) => users::bind_pad(&data, user, &pad),
            UserCmd::Unbind(pad) => users::unbind_pad(&data, &pad),
        };
        self.state.profiles = users::list(&data);
        if let Err(e) = done {
            eprintln!("solui: profiles: {e}");
            self.state.toast(Art::Icon("warn"), tr("Nie udało się zapisać profilu"), &e.to_string(), Tone::Danger);
        }
        true
    }

    /// A profile of this name made and chosen, and the list shown with it in focus.
    fn add_user(&mut self, data: &Path, name: &str) -> std::io::Result<()> {
        let id = users::create(data, name)?;
        users::set_current(data, id)?;
        self.enter_user(data, id, false);
        self.state.set_opt = self.state.profiles.iter().position(|p| p.id == id).unwrap_or(0);
        Ok(())
    }

    /// The current profile deleted, the lowest of the others chosen first, so that nothing of the
    /// profile's is written once its directory is gone.
    fn remove_user(&mut self, data: &Path) -> std::io::Result<()> {
        let id = self.state.user;
        let Some(next) = users::ids(data).into_iter().find(|&other| other != id) else {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the only profile stays"));
        };
        users::set_current(data, next)?;
        self.enter_user(data, next, false);
        self.state.set_opt = 0;
        users::remove(data, id)
    }

    /// A pad connected or pressed: the first since the console started or woke chooses the profile it
    /// is bound to, if that is another than the current one and no game is loaded, and the console
    /// says whose it is. A pad that is bound to none changes nothing, and one that comes later never
    /// switches. The handheld's own buttons are no pad that chooses. True when the screen changed.
    fn pad_chose(&mut self, pad: &str) -> bool {
        // Asleep, the pads are let go of and come back as they please: the one that wakes it chooses.
        if pad == crate::input::BUILTIN || !self.state.pad_chooses || self.state.screen == Screen::Asleep {
            return false;
        }
        self.state.pad_chooses = false;
        if self.game_loaded() {
            return false;
        }
        let Some(data) = self.data.clone() else { return false };
        let Some(id) = users::profile_of(&data, pad).filter(|&id| id != self.state.user) else { return false };
        if !self.switch_user(id) {
            return false;
        }
        let name = self.state.profiles.iter().find(|p| p.id == id).map(users::display_name).unwrap_or_default();
        self.state.toast(Art::Icon("user"), &trf("Profil: {0}", &[&name]), "", Tone::Plain);
        self.rebuild();
        true
    }

    /// The game host opened the game's menu: the menu over its frame, with
    /// its saves as the card has them.
    pub fn menu(&mut self, game: &crate::model::Play, m: crate::model::GameMenu) {
        self.back_from_host = true;
        let s = &mut self.state;
        // Coming back is a touch: the game's length is not idle time.
        (s.idle, s.dimmed) = (0.0, false);
        s.saves.insert((game.sys, game.title), crate::model::saves_on_card(game.sys, &m.dir));
        let frame = Some((m.frame.display().to_string(), m.size));
        let at = crate::model::played(m.played);
        let (sys, title, dir) = (game.sys, game.title, Some(m.dir));
        s.playing = Some(crate::model::Playing { sys, title, seed: 0, at, frame, dir });
        s.ig = crate::model::Ig {
            discs: m.discs, selected_disc: m.discs.map_or(0, |(n, _)| n), ..Default::default()
        };
        s.modal = None;
        go(s, Screen::InGame);
        self.rebuild();
    }

    /// The next thing the game's menu asks of the game host, in the order it was asked.
    pub fn take_host(&mut self) -> Option<crate::model::HostCmd> {
        self.state.host_cmds.pop_front()
    }

    /// Only a successful swap changes the number shown as in the drive.
    pub fn disc_changed(&mut self, n: usize, ok: bool) {
        let s = &mut self.state;
        if let Some((current, _)) = &mut s.ig.discs {
            if ok {
                *current = n;
            }
            s.ig.selected_disc = *current;
            let sub = trf("W napędzie jest płyta {0}.", &[&current.to_string()]);
            if ok {
                s.toast(Art::Icon("drive"), tr("Zmieniono płytę"), &sub, Tone::Plain);
            } else {
                s.toast(Art::Icon("warn"), tr("Nie udało się zmienić płyty"), &sub, Tone::Danger);
            }
        }
        self.rebuild();
    }

    /// The game host saved state n: the menu's states again from the card.
    pub fn saved(&mut self, n: u32) {
        let s = &mut self.state;
        if let Some(p) = s.playing.clone()
            && crate::model::supports_states(p.sys)
            && let Some(dir) = &p.dir
        {
            s.saves.insert((p.sys, p.title), crate::model::saves_on_card(p.sys, dir));
            let sub = trf("Przy {0} gry · {1}", &[&p.at, p.title]);
            s.toast(Art::Icon("save"), &trf("Stan {0} zapisany", &[&n.to_string()]), &sub, Tone::Plain);
        }
        self.rebuild();
    }

    pub fn save_failed(&mut self) {
        self.state.toast(Art::Icon("warn"), tr("Nie udało się zapisać stanu"),
            tr("Sprawdź wolne miejsce na karcie i spróbuj ponownie."), Tone::Danger);
        self.rebuild();
    }

    /// Shows the games on the card (games.rs) instead of the mockup's, on a
    /// console's own run: nothing played, suspended or starred yet.
    pub fn use_games(&mut self, dir: &Path) {
        crate::games::open(dir);
        let s = &mut self.state;
        (s.history, s.in_ram, s.home_idx) = (!crate::model::recent().is_empty(), false, 0);
        (s.favs, s.favs_parked) = (Vec::new(), Vec::new());
        s.lib_game.clear();
        counted(s);
        if let Some(store) = &mut self.store {
            store.load_favourites(&mut self.state);
        }
        self.rebuild();
    }

    /// The card's mark of a resolution being tried (resolution.try) made to say what the state does,
    /// the frontend starting again in it. The mark is written whole or not at all.
    fn mark_resolution(&mut self) {
        let Some(mark) = self.res_mark.as_ref().filter(|_| self.state.res_try != self.res_marked) else { return };
        let done = if self.state.res_try { crate::store::write_atomic(mark, b"") } else { std::fs::remove_file(mark) };
        match done {
            Ok(()) => self.res_marked = self.state.res_try,
            Err(e) => eprintln!("solui: {}: {e}", mark.display()),
        }
    }

    /// The tree for the state as it is now, laid out; what moves heads for
    /// its new place, and new pictures are asked for. A setting changed
    /// goes to the card.
    fn rebuild(&mut self) {
        let t0 = std::time::Instant::now();
        // A resolution being tried is marked on the card before the settings that change it are
        // written, and the mark taken off after the ones that end the try: a power cut between the
        // two leaves the mark, so the next start asks, not the new resolution with no question.
        if self.state.res_try {
            self.mark_resolution();
        }
        if let Some(store) = &mut self.store {
            store.keep(&self.state);
        }
        if !self.state.res_try {
            self.mark_resolution();
        }
        let t1 = std::time::Instant::now();
        let view = view_of(&self.state);
        if view != self.view {
            let tree = match self.views.iter().position(|(v, _)| *v == view) {
                Some(i) => self.views.remove(i).1,
                None => Tree::new(),
            };
            self.views.push((self.view, std::mem::replace(&mut self.tree, tree)));
            if self.views.len() > VIEWS {
                self.views.remove(0);
            }
            self.view = view;
        }
        build(&mut self.spare, &self.state);
        // The colour of the console in view, for a handheld's lights; kept on screens with none.
        if let Some(wave) = self.spare.wave.filter(|_| self.hw.is_some()) {
            self.hue = handheld::hue_of_wave(wave);
        }
        let t2 = std::time::Instant::now();
        // Laid out again only where it changed.
        self.tree.update(&mut self.spare);
        let t3 = std::time::Instant::now();
        self.motions.retarget(&self.tree);
        self.want_pictures();
        self.hardware();
        self.rebuilt = [t1 - t0, t2 - t1, t3 - t2, t3.elapsed()];
    }

    /// Hands a button press to the screen; true if it changed anything.
    pub fn input(&mut self, a: Action) -> bool {
        // The handheld's power button, pressed to wake it from a suspend, is not a press after it.
        let woken = self.woke.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1));
        if woken && matches!(a, Action::Power | Action::PowerHold) {
            return false;
        }
        self.state.idle = 0.0;
        let mut changed = input(&mut self.state, a);
        changed |= self.user_cmd();
        // The pad that pressed, if it is the first since the console started or woke, chooses a profile.
        if let Some(pad) = self.state.pressed_by.clone() {
            changed |= self.pad_chose(&pad);
        }
        if changed {
            self.rebuild();
        }
        changed
    }

    /// Takes in the pictures decoded since the last call: whether any came,
    /// and whether more are coming.
    pub fn receive(&mut self, gl: &glow::Context, images: &mut Images) -> (bool, bool) {
        let (came, loading) = self.pictures.receive(gl, images);
        if self.pictures.full {
            // Out of room: start the atlas again with what this screen shows.
            eprintln!("solui: the image atlas is full: it starts again with this screen's pictures");
            images.reset();
            self.pictures.clear();
            self.want_pictures();
            return (true, true);
        }
        (came, loading)
    }

    /// The pictures this screen asked for in the atlas before it is drawn, whole at once: a game's
    /// menu must not show its frame coming up from black. Bounded, a card's slowness shows as the
    /// usual fade instead of the menu waiting for it.
    pub fn settle_pictures(&mut self, gl: &glow::Context, images: &mut Images) {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(150);
        while self.receive(gl, images).1 && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.pictures.settle();
    }

    fn want_pictures(&mut self) {
        self.pictures.screen();
        let mut stack = vec![self.tree.root()];
        while let Some(node) = stack.pop() {
            if let Content::Picture(p) = &self.tree.item(node).content {
                self.pictures.want(p);
            }
            stack.extend(self.tree.children(node));
        }
    }

    /// Seconds until the screen changes by itself with nothing moving: the
    /// "searching" dots step (every 500 ms), a notification closes or the
    /// next opens, a background event comes, the pads' charge and the
    /// network's link are asked again, a pad not back after the start counts
    /// as none.
    pub fn wake_in(&self) -> Option<f32> {
        if !self.timers {
            return None;
        }
        let s = &self.state;
        let seek = seeking(s).then(|| 0.5 - s.seek_clock);
        let toast = s.toast.as_ref().filter(|_| s.osd.is_none()).map(|_| {
            if s.toast_clock < TOAST_SHOWN { TOAST_SHOWN - s.toast_clock } else { TOAST_SHOWN + TOAST_CLOSING - s.toast_clock }
        });
        let later = s.later.iter().map(|&(left, _)| left).reduce(f32::min);
        // sold's answers are looked for ten times a second.
        let net = self.net.as_ref().filter(|n| n.busy()).map(|_| 0.1);
        let pairing = (self.sold.is_some() && (pairing_open(s) || party::poll(s))).then_some(0.1);
        let sleep = sleep_after(s).filter(|_| s.console && sleeps(s)).map(|after| after - s.idle);
        // Not asleep: the pads are off then, and the console rests.
        let asks = (s.net && s.screen != Screen::Asleep).then(|| self.charge_in.min(self.link_in));
        let grace = self.pads_grace.map(|at| PAD_GRACE - at.elapsed().as_secs_f32());
        // The menus dimming, a dimmed screen's message moving on the minute; the pairing
        // screen's hints and its dimming.
        let dim = match (s.handheld, s.dimmed) {
            (true, false) if dim_screen(s) => handheld::dim_after(s).map(|after| after - s.idle),
            (true, _) => None,
            (false, true) => Some(60.0 - (s.idle - DIM_AFTER).rem_euclid(60.0)),
            (false, false) => dims(s).then(|| DIM_AFTER - s.idle),
        };
        let pair_wait = (s.console && matches!(s.screen, Screen::Pair | Screen::PairLost)).then(|| match s.shown_for {
            t if t < PAIR_HINTS_AFTER => PAIR_HINTS_AFTER - t,
            t if t < PAIR_DIM_AFTER => PAIR_DIM_AFTER - t,
            t => 60.0 - (t - PAIR_DIM_AFTER).rem_euclid(60.0),
        });
        // A resolution's countdown to going back, a second at a time.
        let res = s.res_left.map(|left| left - (left.ceil() - 1.0));
        let osd = s.osd.map(|(_, left)| if left > TOAST_CLOSING { left - TOAST_CLOSING } else { left });
        let cell = (self.hw.is_some() && s.screen != Screen::Asleep).then_some(self.cell_in);
        // Podkręcanie's sensors, a second at a time while it shows; its test's seconds counting down.
        let oc = (s.oc.offer > 0 && (self.oc_test.is_some() || s.oc.test_left.is_some() || (self.oc_data.is_some() && oc_shows(s))))
            .then(|| if self.oc_data.is_some() { self.oc_in } else { s.oc.test_left.unwrap_or(1.0).min(1.0) });
        // The status clock keeps changing even when no input or network poll wakes the UI.
        let now = crate::model::now();
        let clock = (s.screen != Screen::Asleep && now >= crate::model::SANE).then(|| (60 - now % 60) as f32);
        [seek, toast, later, net, pairing, sleep, asks, grace, dim, pair_wait, res, osd, cell, oc, clock]
            .into_iter()
            .flatten()
            .reduce(f32::min)
            .map(|t| t.max(0.0))
    }

    /// The pads connected now (Input::pads), on the console's own run: the
    /// status and the players follow them; the last one gone asks for a pad
    /// (pad-off), one back closes that (pad-back). The first count, at
    /// start, only sets them: a pad reconnects seconds after the console
    /// starts. True when anything changed.
    pub fn pads_now(&mut self, pads: usize, seats: [Option<crate::input::Seat>; crate::input::PLAYERS]) -> bool {
        // The first pad there, for the profile it chooses (after the count: a pad that wakes the console).
        let first = seats.iter().flatten().map(|seat| seat.id.to_owned()).find(|id| id != crate::input::BUILTIN);
        let changed = self.pads_counted(pads, seats);
        if first.is_some_and(|pad| self.pad_chose(&pad)) {
            return true;
        }
        // A hotplug can be the only event in a frame, with no press to rebuild the list.
        if changed {
            self.rebuild();
        }
        changed
    }

    /// The pads counted and seated (pads_now), before the first of them chooses.
    fn pads_counted(&mut self, pads: usize, seats: [Option<crate::input::Seat>; crate::input::PLAYERS]) -> bool {
        let s = &mut self.state;
        if !s.console {
            return false;
        }
        // Who plays as whom: a pad come or gone while others play is said, not at the start or asleep.
        let say = self.pads_seen.is_some() && s.screen != Screen::Asleep;
        let reseated = players::seats_now(s, seats, say);
        if self.pads_seen == Some(pads) {
            return reseated;
        }
        let was = self.pads_seen.replace(pads);
        s.pads = pads;
        // A handheld's own pad is always there: Bluetooth pads come and go as players 2 to 4 (said
        // by seats_now), and none gone leaves it without a pad.
        if s.handheld {
            (s.pads, s.pad_on) = (pads.max(1), true);
            if was.is_some_and(|was| pads > was) {
                self.charge_in = self.charge_in.min(3.0);
            }
            return true;
        }
        // A pad connected by USB needs no BlueZ pairing result.
        if pads > 0 && !s.setup_done && s.screen == Screen::Pair {
            setup::pair_ok(s);
        }
        // At the start a paired pad comes back a few seconds after the screen: not
        // "no pad" until it has had the time.
        if was.is_none() && pads == 0 && s.paired {
            self.pads_grace = Some(std::time::Instant::now());
            return true;
        }
        if pads > 0 {
            self.pads_grace = None;
        }
        // Asleep, the pads were let go of (sold pad off): one turned on again by its
        // Xbox button connects back and wakes the console, unless it never went.
        if s.screen == Screen::Asleep {
            let a_while = self.asleep_at.is_some_and(|at| at.elapsed() > std::time::Duration::from_secs(5));
            if a_while && was.is_some_and(|was| pads > was) {
                wake(s);
            }
            s.pad_on = pads > 0;
            return true;
        }
        // A pad come: its charge soon, as BlueZ reads its Battery Service.
        if was.is_some_and(|was| pads > was) {
            self.charge_in = self.charge_in.min(3.0);
        }
        match was {
            Some(0) if pads > 0 => {
                event(s, "pad-back");
            }
            Some(_) if pads == 0 => {
                event(s, "pad-off");
            }
            _ => {}
        }
        s.pad_on = pads > 0;
        true
    }

    /// Asleep on the console's own run: the pads let go of as it falls
    /// asleep (sold pad off), so they turn off rather than run their
    /// batteries down.
    fn pads_asleep(&mut self) {
        let asleep = self.state.console && self.state.screen == Screen::Asleep;
        if asleep == self.asleep_at.is_some() {
            return;
        }
        self.asleep_at = asleep.then(std::time::Instant::now);
        if let Some(sold) = self.sold.as_ref().filter(|_| asleep) {
            pads_off(sold);
        }
    }

    /// The TV's remote: once a TV answers over HDMI-CEC, `sold cec follow`
    /// answers it for the console for as long as solui runs (it goes with
    /// it), so the TV sends its remote's keys, which come as input.
    fn follow_tv(&mut self) {
        let Some(sold) = self.sold.as_ref().filter(|_| self.state.cec && !self.tv_followed) else { return };
        self.tv_followed = true;
        let null = std::process::Stdio::null;
        match std::process::Command::new(sold).args(["cec", "follow"]).stdout(null()).stdin(null()).spawn() {
            Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
            Err(e) => eprintln!("solui: sold cec follow: {e}"),
        }
    }

    /// Pairing a pad, in the console's own run: sold looks for one while a
    /// pairing screen is open and is stopped when it closes; what it hears
    /// moves the screens on as the mockup's events do. True when it did.
    fn pads(&mut self, secs: f32) -> bool {
        let App { state: s, sold, pairing, .. } = self;
        let Some(sold) = sold else { return false };
        if let Some(Modal::Party(status)) = s.modal {
            return party::discovery(s, status, pairing, sold, secs);
        }
        if !pairing_open(s) {
            *pairing = None;
            return false;
        }
        let mut changed = false;
        for news in pairing.get_or_insert_with(|| crate::pads::Pairing::start(sold)).news() {
            changed |= match news {
                crate::pads::Heard::Found(_) => event(s, "pad-pairing"),
                crate::pads::Heard::Paired(address) => {
                    s.paired_pad = Some(address.to_lowercase());
                    setup::pair_ok(s);
                    true
                }
                // Back to holding the pairing button, with the error shown.
                crate::pads::Heard::Failed(_) => {
                    if s.screen == Screen::PairConnecting {
                        go(s, Screen::Pair);
                    }
                    event(s, "pair-fail")
                }
                // Kept until the screen closes, so a sold that cannot run is
                // not started again ten times a second.
                crate::pads::Heard::Searching | crate::pads::Heard::Ended => false,
            };
        }
        changed
    }

    /// Lets time pass for the "searching" dots, by the clock: the frame loop
    /// sleeps between their steps. True when they stepped.
    pub fn passed(&mut self, secs: f32) -> bool {
        if !self.timers {
            return false;
        }
        self.follow_tv();
        let mut changed = self.pads(secs);
        changed |= self.suspend();
        self.pads_asleep();
        changed |= self.overclock(secs);
        // A paired pad not back in time after the start: none, as the status says from then.
        if self.pads_grace.is_some_and(|at| at.elapsed().as_secs_f32() >= PAD_GRACE) && !self.state.handheld {
            self.pads_grace = None;
            if self.pads_seen == Some(0) {
                let s = &mut self.state;
                s.pad_on = false;
                // Nothing to drive the console with: the screen of a pad that did not come back, as a
                // cold start without one in the mockup, which looks for a pad in pairing mode too (sold
                // pad pair runs while it is open); the pad back, or paired, goes on to Start.
                if s.setup_done && !pairing_open(s) && !matches!(s.screen, Screen::Asleep | Screen::Off | Screen::PowerOff) {
                    (s.lost, s.modal) = (true, None);
                    if s.screen == Screen::Boot {
                        s.after_boot = Some(Screen::PairLost);
                    } else {
                        go(s, Screen::PairLost);
                    }
                }
                changed = true;
            }
        }
        let s = &mut self.state;
        let now = crate::model::now();
        let minute = (now >= crate::model::SANE).then_some(now / 60);
        if s.clock_min != minute {
            s.clock_min = minute;
            changed = true;
        }
        if seeking(s) {
            s.seek_clock += secs;
            if s.seek_clock >= 0.5 {
                s.seek_step += 1;
                s.seek_clock = 0.0;
                changed = true;
            }
        } else {
            s.seek_clock = 0.0;
        }
        // The game host held the display and the buttons, not this loop, however long: its length
        // is no idle time, and a notification put up on the way back must be drawn before it ages.
        // (Everything else here follows the clock as reported.)
        let ui = if std::mem::take(&mut self.back_from_host) { secs.min(BACK_PASS) } else { secs };
        changed |= handheld::messages(s, ui);
        let mut due = Vec::new();
        s.later.retain_mut(|(left, what)| {
            *left -= secs;
            if *left <= 0.0 {
                due.push(*what);
            }
            *left > 0.0
        });
        for what in due {
            later(s, what);
            changed = true;
        }
        // The network's link as it is, every half a minute on the console's own run.
        self.link_in -= secs;
        if s.net && s.screen != Screen::Asleep && self.link_in <= 0.0 {
            self.link_in = 30.0;
            s.net_asks.push(crate::model::NetAsk::Status);
        }
        // A handheld's battery, every half a minute, and asleep, suspended.
        self.cell_in -= secs;
        if let Some(hw) = self.hw.as_ref().filter(|_| self.cell_in <= 0.0 && s.screen != Screen::Asleep) {
            self.cell_in = 30.0;
            if let Some(b) = hw.battery().filter(|&b| s.cell != Some(b)) {
                handheld::battery(s, b);
                changed = true;
            }
        }
        // Empty, read now, after a game, on waking or at the start: powered off before it cuts out.
        changed |= handheld::empty_off(s);
        // The pads' charge, every half a minute on the console's own run.
        self.charge_in -= secs;
        if s.net && s.screen != Screen::Asleep && self.charge_in <= 0.0 {
            self.charge_in = 30.0;
            s.net_asks.push(crate::model::NetAsk::Battery);
        }
        // Idle for as long as Settings say: asleep, on the console's own run. Five idle
        // minutes before that, the menus dim; on a dimmed screen the message moves each minute.
        s.idle += ui;
        let minute = |t: f32, from: f32| ((t - from) / 60.0).floor();
        if s.dimmed && !s.handheld && minute(s.idle, DIM_AFTER) > minute(s.idle - ui, DIM_AFTER) {
            s.dim_pos += 1;
            changed = true;
        } else if !s.dimmed && dims_now(s) {
            (s.dimmed, s.dim_pos) = (true, s.dim_pos + 1);
            changed = true;
        }
        // The pairing screen's own, waiting for a pad on the console: its hints after a
        // minute, then dimmed, its message moving each minute.
        s.shown_for += secs;
        if s.console && matches!(s.screen, Screen::Pair | Screen::PairLost) {
            if !s.pair_hints && s.shown_for >= PAIR_HINTS_AFTER {
                (s.pair_hints, changed) = (true, true);
            }
            let moved = minute(s.shown_for, PAIR_DIM_AFTER) > minute(s.shown_for - secs, PAIR_DIM_AFTER);
            if s.shown_for >= PAIR_DIM_AFTER && (!s.pair_dim || moved) {
                (s.pair_dim, s.dim_pos, changed) = (true, s.dim_pos + 1, true);
            }
        }
        if s.console && sleeps(s) && sleep_after(s).is_some_and(|after| s.idle >= after) {
            sleep_now(s);
            changed = true;
        }
        // A resolution just switched to, not kept in time: back to the one before.
        if let Some(left) = s.res_left {
            let now = left - secs;
            if now <= 0.0 {
                settings::res_back(s);
            } else {
                s.res_left = Some(now);
            }
            changed |= now <= 0.0 || now.ceil() < left.ceil();
        }
        // Restarting or powering off, once its screen is on: the boot screen
        // for a second, the power-off one as long as its bar runs.
        if let Some(power) = s.power.take() {
            let (wait, command) = match power {
                crate::model::Power::Reboot => (1, "reboot"),
                crate::model::Power::Off => (3, "poweroff"),
                // As sold's update starts its new slot: the card read-only first, as sol-reboot
                // goes straight to the kernel.
                crate::model::Power::TryBoot => {
                    (1, "mount -o remount,ro /games; mount -o remount,ro /data; sol-reboot '0 tryboot'")
                }
            };
            eprintln!("solui: {command} in {wait} s");
            let line = format!("sleep {wait}; sync; {command}");
            if let Err(e) = std::process::Command::new("sh").args(["-c", &line]).spawn() {
                eprintln!("solui: {command}: {e}");
            }
        }
        if let Some(net) = &mut self.net {
            for heard in net.heard() {
                network::heard(s, heard);
                changed = true;
            }
            // One run for the same ask made twice over (a batch of uploads).
            s.net_asks.dedup();
            for ask in s.net_asks.drain(..) {
                net.ask(ask);
            }
            // The card shared while the screens of the cable are open.
            let disk = s.usb_disk && matches!(s.screen, Screen::GamesUsbWait | Screen::GamesUsb);
            if disk != self.disking {
                self.disking = disk;
                if !disk {
                    net.stop_disk();
                } else if !net.disk() {
                    network::heard(s, crate::net::Heard::Disk(crate::net::Disk::Ended(Some("sold".into()))));
                    changed = true;
                }
            }
            let serve = matches!(s.screen, Screen::Webpanel | Screen::CloudLink | Screen::RaLogin) && s.wifi_net.is_some();
            if serve != self.serving {
                self.serving = serve;
                if !serve {
                    net.stop();
                } else if !net.serve() {
                    network::heard(s, crate::net::Heard::Web(crate::net::Web::Ended));
                    changed = true;
                }
            }
        } else {
            s.net_asks.clear();
        }
        if changed {
            self.rebuild();
        }
        // Fallen asleep from idleness just now: suspended and the pads let go of in this pass too,
        // as asleep nothing asks for another (wake_in), and the handheld would go on draining awake
        // and the TV's pad stay connected until a press.
        changed |= self.suspend();
        self.pads_asleep();
        changed
    }

    /// A hardware event (event()); true if the screen took it.
    pub fn event(&mut self, name: &str) -> bool {
        // A simulated handheld's battery: low (as a pad's in the mockup), and low again empty, or a
        // charger plugged in and out, read at once.
        let simulated = self.hw.as_ref().and_then(|hw| hw.simulated()).map(|mut sim| {
            let b = &mut sim.battery;
            match name {
                "low-battery" => (b.percent, b.charging) = (if b.percent <= 12 && !b.charging { 2 } else { 12 }, false),
                "charger" => b.charging = !b.charging,
                _ => {}
            }
            *b
        });
        if let Some(b) = simulated.filter(|_| matches!(name, "low-battery" | "charger")) {
            handheld::battery(&mut self.state, b);
            self.rebuild();
            return true;
        }
        let taken = event(&mut self.state, name);
        if taken {
            self.rebuild();
        }
        taken
    }

    /// Advances what moves by dt seconds, and the timers; true while
    /// anything moves or waits.
    pub fn step(&mut self, dt: f32) -> bool {
        let mut waiting = false;
        if self.timers
            && let Some((left, total, then)) = self.state.timer
        {
            waiting = true;
            if left - dt <= 0.0 {
                self.state.timer = None;
                setup::then(&mut self.state, then);
            } else {
                self.state.timer = Some((left - dt, total, then));
            }
            self.rebuild();
        }
        let moving = self.motions.step(dt);
        self.pictures.step(dt) || moving || waiting
    }

    pub fn paint(&mut self, batch: &mut Batch) {
        paint::paint(&self.tree, &self.motions, &self.pictures, &mut self.wave, batch);
    }

    /// The boxes on screen, as JSON (ui::dump).
    pub fn dump(&self) -> String {
        ui::dump(&self.tree, &self.motions)
    }
}

/// The screen in its .scr, as the mockup's render() puts it, dimmed under a
/// modal, then the modal, and the corner notifications grow out of. While
/// the picture is fitted to the TV, the whole screen shrinks with it.
fn build(t: &mut Tree, s: &State) {
    t.handheld = s.handheld;
    t.playstation = players::playstation(s);
    crate::model::set_english(s.setting("system.lang") == Some(1));
    t.set_scale(if s.screen == Screen::EdgesFit { s.cal_draft } else { s.cal } / 100.0);
    // Dimmed to protect the TV (idleDimHtml): when the console falls asleep, if it does. A
    // handheld's screen only goes darker (App::hardware), its picture kept.
    if s.dimmed && !s.handheld {
        let under = match sleep_after(s) {
            Some(after) => {
                let left = ((after - s.idle) / 60.0).ceil().max(1.0).to_string();
                trf("Naciśnij dowolny przycisk · konsola zaśnie za {0} min", &[&left])
            }
            None => tr("Naciśnij dowolny przycisk.").to_owned(),
        };
        t.el("scr", css().fill().bg(ui::BG), |t| setup::dim(t, s, tr("Ekran przygaszony, żeby chronić telewizor."), &under));
        toasts(t, s);
        return;
    }
    let scr = css().fill().bg(ui::BG);
    // opacity: .3, as one group over the screen's background, under a modal or the system menu.
    let dim = s.modal.is_some() || s.sys_menu.is_some();
    let (class, scr) = if dim { ("scr is-dim", scr.dim(0.3, ui::BG)) } else { ("scr", scr) };
    t.el(class, scr, |t| match s.screen {
        Screen::Home => home::build(t, s),
        Screen::Settings => settings::build(t, s),
        Screen::Library => library::build(t, s),
        Screen::Game => game::build(t, s),
        Screen::Launch => launch_screen(t, s),
        Screen::Play => ingame::play_screen(t, s),
        Screen::InGame => ingame::build(t, s),
        Screen::Match => matching::build(t, s),
        Screen::Wifi | Screen::Webpanel | Screen::CloudLink | Screen::RaLogin => network::build(t, s),
        Screen::ProfileName => settings::name_build(t, s),
        _ => setup::build(t, s),
    });
    sysmenu::build(t, s);
    if let Some(modal) = s.modal {
        t.el("", css().fill(), |t| match modal {
            Modal::SaveConflict | Modal::SaveDelete | Modal::GameFresh => game::modal(t, s, modal),
            Modal::IgReset => ingame::modal(t, s),
            Modal::Party(status) => party::build(t, s, status),
            Modal::Players => players::modal(t, s),
            Modal::SysRestart | Modal::SysOff | Modal::ResChange | Modal::ResKeep | Modal::RaOut | Modal::ProfileDelete => {
                settings::modal(t, s, modal)
            }
            Modal::OcOn | Modal::OcTest | Modal::OcKeep | Modal::OcFailed | Modal::OcOff => overclock::modal(t, s, modal),
            Modal::PadOff => {
                let frame = css().abs().left_pct(0.5).top_pct(0.5).translate_own(-0.5, -0.5).w(1040.0).grid();
                let cols = vec![taffy::prelude::length(128.0), taffy::prelude::fr(1.0)];
                t.el("modal", frame.cols(cols).gap(S7).items(AlignItems::CENTER).pad(S8, S8).r(R_PANEL).bg(SURFACE), |t| {
                    common::ic(t, "padOff", common::Tone::Accent, true, css());
                    t.el("", css(), |t| {
                        t.text("h-m", common::h_m(), tr("Pad rozłączony"));
                        let lead = tr("Włącz pad przyciskiem Xbox lub PS. Gra na Ciebie czeka.");
                        t.text("lead", common::lead().mt(S3), lead);
                    });
                });
            }
        });
    }
    notices(t, s);
}

/// Also drawn over a running game, with no screen or background behind these nodes.
pub(crate) fn notices(t: &mut Tree, s: &State) {
    t.handheld = s.handheld;
    crate::model::set_english(s.setting("system.lang") == Some(1));
    match s.osd {
        Some(_) => handheld::osd(t, s),
        None => toasts(t, s),
    }
}

/// A game loading: on black, its Quick Resume frame or its cover, the title
/// and a bar.
fn launch_screen(t: &mut Tree, s: &State) {
    let Some(l) = s.launch else {
        return;
    };
    let sys = crate::model::system_by_id(l.sys);
    let game = crate::model::game(l.sys, l.title);
    let column = css().fill().col().center().justify(JustifyContent::CENTER).gap(S4).bg(Rgba::hex(0x000000));
    t.el("launch", column, |t| {
        if l.qr {
            t.el("launch-frame", css().rel().size(640.0, 448.0).mb(S5).r(R_PANEL).clip().bg(Rgba::hex(0x000000)), |t| {
                // The frame at the whole-number scale closest to 448 lines, cropped or letterboxed:
                // on the card the game host's (the state's, or Quick Resume's), else the mockup's.
                let saved = crate::games::saves_dir(l.sys, l.title).map(|dir| match l.state {
                    Some(n) => dir.join(format!("state-{n}.ppm")),
                    None => dir.join("qr.ppm"),
                });
                let saved = saved.and_then(|path| Some((crate::model::ppm_head(&path)?.0, path.display().to_string())));
                let ((w, h), path) = match (saved, game.filter(|g| g.snap.is_some())) {
                    (Some(saved), _) => saved,
                    (None, Some(g)) => (g.snap.unwrap_or(sys.res), format!("snap/{}.webp", g.img)),
                    (None, None) => (sys.res, format!("shots/{}-{}.webp", l.sys, l.seed)),
                };
                let k = (448.0 / f32::from(h)).round().max(1.0);
                let centred = css().abs().left_pct(0.5).top_pct(0.5).translate_own(-0.5, -0.5);
                t.picture("frame", centred.size(f32::from(w) * k, f32::from(h) * k), Picture { path, fit: Fit::Fill, shrink: None });
            });
        } else {
            // The cover box takes the console's box shape, 360 tall.
            let w = (360.0 * 216.0 / sys.tile).round();
            t.el("launch-cover", css().rel().size(w, 360.0).mb(S5).r(R_PANEL).clip(), |t| {
                if let Some(g) = game {
                    common::cover_lg(t, l.sys, l.title, g.img, (w as u32, 360));
                }
            });
        }
        t.text("h-m", common::h_m(), l.title);
        let share = s.timer.map_or(0.0, |(left, total, _)| ((total - left) / (total - 0.3)).min(1.0));
        common::loadbar(t, css().mt(S5), share);
    });
}

/// The notification showing, in the status pill's corner: it opens out of
/// the pill, left and down, and closes back into it.
fn toasts(t: &mut Tree, s: &State) {
    t.el("toasts", css().abs().right(SAFE_X).top(SAFE_Y).z(2), |t| {
        let Some(toast) = &s.toast else {
            return;
        };
        let open = s.toast_clock < TOAST_SHOWN;
        let class = format!(
            "toast{}{}",
            match toast.tone {
                Tone::Accent => " is-accent",
                Tone::Danger => " is-danger",
                Tone::Plain => "",
            },
            if open { " in" } else { "" }
        );
        let capsule = css().flex().center().gap(S4).max_w(640.0).min_h(96.0).pad4(S4, S6, S4, S4).r(48.0);
        let capsule = capsule.bg(Rgba::hex(0x1d1d21)).motion(Motion::Reveal(format!("toast{}", s.toast_serial), open));
        t.el(&class, capsule, |t| {
            match toast.art {
                // A game with box art; one read from the card without any yet has the play glyph.
                Art::Game(sys, title) if crate::model::game(sys, title).is_some_and(|g| !g.img.is_empty()) => {
                    let g = crate::model::game(sys, title).unwrap();
                    let art = Picture { path: crate::model::boxart(g.img), fit: Fit::Cover(0.5, 0.2), shrink: Some((64, 64)) };
                    t.picture("", css().rigid().size(64.0, 64.0).r(R_PILL), art);
                }
                art => {
                    let icon = if let Art::Icon(icon) = art { icon } else { "play" };
                    let color = match toast.tone {
                        Tone::Accent => ACCENT,
                        Tone::Danger => DANGER,
                        Tone::Plain => TEXT,
                    };
                    t.icon("", css().ml(S3).color(color), icon, I_L);
                }
            }
            t.el("", css().shrinks(), |t| {
                t.text("", css().ellipsis().fs(T_S).fw(600.0).lh(1.2), &toast.title);
                if !toast.sub.is_empty() {
                    t.text("", css().ellipsis().fs(T_XS).color(TEXT_2), &toast.sub);
                }
            });
        });
    });
}

/// A button, as the mockup's press() hands it on: screens before a pad take
/// none, a modal takes them before the screen, and the Xbox button does
/// what the screen leaves to it (the system overlay, sleep: to come).
fn input(s: &mut State, a: Action) -> bool {
    // A handheld's own keys first: its volume, brightness and power button work on every screen.
    if s.handheld
        && let Some(done) = handheld::keys(s, a)
    {
        return done;
    }
    // Dimmed: a button brings the screen back and does nothing else; holding the Xbox
    // button still puts the console to sleep. The pairing screen's dimming the same.
    if s.dimmed {
        s.dimmed = false;
        if a != Action::GuideHold {
            return true;
        }
    }
    if s.pair_dim && pairing_open(s) {
        (s.pair_dim, s.shown_for) = (false, PAIR_HINTS_AFTER);
        return true;
    }
    let no_input = matches!(
        s.screen,
        Screen::Boot
            | Screen::Pair
            | Screen::PairConnecting
            | Screen::PairLost
            | Screen::GamesSdOff
            | Screen::PowerOff
            | Screen::Off
            | Screen::Launch
            | Screen::GamesScan
    );
    // Pairing opened from Settings: the pad in hand still works, and B goes
    // back there.
    if pairing_open(s) && s.pair_settings {
        if a != Action::Back {
            return false;
        }
        settings::pairing_closed(s);
        return true;
    }
    // The TV's remote, or a keyboard, with no pad (a pad's press comes with its pad): OK or Back
    // takes the console on without one.
    if s.console && s.pressed_by.is_none() && matches!(a, Action::Accept | Action::Back) {
        if s.modal == Some(Modal::PadOff) {
            s.modal = None;
            return true;
        }
        if s.screen == Screen::PairLost {
            s.lost = false;
            go(s, Screen::Home);
            s.toast(Art::Icon("tv"), tr("Sterujesz pilotem"), tr("Naciśnij Xbox lub PS, żeby połączyć pad"), Tone::Plain);
            return true;
        }
    }
    if no_input || s.modal == Some(Modal::PadOff) {
        return false;
    }
    // Asleep, only the Xbox button counts: it wakes the screen slept on.
    if s.screen == Screen::Asleep {
        if matches!(a, Action::Guide | Action::GuideHold) {
            wake(s);
            return true;
        }
        return false;
    }
    if s.modal == Some(Modal::IgReset) {
        return ingame::modal_input(s, a);
    }
    if matches!(s.modal, Some(Modal::Party(_))) {
        return party::input(s, a);
    }
    if s.modal == Some(Modal::Players) {
        return players::input(s, a);
    }
    let asks = [Modal::SysRestart, Modal::SysOff, Modal::ResChange, Modal::ResKeep, Modal::RaOut, Modal::ProfileDelete];
    if s.modal.is_some_and(|modal| asks.contains(&modal)) {
        return settings::modal_input(s, a);
    }
    if matches!(s.modal, Some(Modal::OcOn | Modal::OcTest | Modal::OcKeep | Modal::OcFailed | Modal::OcOff)) {
        return overclock::input(s, a);
    }
    if s.modal.is_some() {
        return game::modal_input(s, a);
    }
    if s.sys_menu.is_some() {
        return sysmenu::input(s, a);
    }
    // In a list of games LB and RB step through the consoles instead.
    let sections = matches!(s.screen, Screen::Home | Screen::Library | Screen::Settings)
        && !(s.screen == Screen::Library && s.lib_games && !s.empty);
    let taken = (sections && tab_input(s, a))
        || match s.screen {
            Screen::Home => home::input(s, a),
            Screen::Settings => settings::input(s, a),
            Screen::Library => library::input(s, a),
            Screen::Game => game::input(s, a),
            Screen::Play => ingame::play_input(s, a),
            Screen::InGame => ingame::input(s, a),
            Screen::Match => matching::input(s, a),
            Screen::Wifi | Screen::Webpanel | Screen::CloudLink | Screen::RaLogin => network::input(s, a),
            Screen::ProfileName => settings::name_input(s, a),
            _ => setup::input(s, a),
        };
    match a {
        _ if taken => true,
        Action::Guide => {
            s.sys_menu = Some(0);
            true
        }
        Action::GuideHold => {
            sleep_now(s);
            true
        }
        _ => false,
    }
}

/// LB and RB between the sections, and the tab bar once it has focus
/// (tabInput).
fn tab_input(s: &mut State, a: Action) -> bool {
    let i = TABS.iter().position(|&(screen, _)| screen == s.screen).unwrap_or(0);
    let step = match a {
        Action::PrevTab => Some(-1),
        Action::NextTab => Some(1),
        Action::Left if s.tabs_focus => Some(-1),
        Action::Right if s.tabs_focus => Some(1),
        _ => None,
    };
    if let Some(step) = step {
        let j = (i as i32 + step).clamp(0, TABS.len() as i32 - 1) as usize;
        if j != i {
            // As go() does: a section opens at its top.
            s.screen = TABS[j].0;
            s.in_page = false;
            s.lib_games = false;
            // Settings come into view on their page as left, the TV's perhaps (ask_tv).
            if s.screen == Screen::Settings {
                settings::ask_tv(s);
            }
        }
        return true;
    }
    if s.tabs_focus {
        if matches!(a, Action::Down | Action::Accept | Action::Back) {
            s.tabs_focus = false;
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_wakes_an_idle_screen_and_tracks_hour_corrections() {
        let now = crate::model::now();
        assert!(now >= crate::model::SANE);
        let mut state = State::daily();
        state.net = false;
        state.console = false;
        let mut app = App::new(Path::new("/nonexistent"), state);
        let wait = app.wake_in().expect("the clock schedules a redraw without input or network");
        assert!(wait > 0.0 && wait <= 60.0);
        app.passed(0.0);
        let minute = app.state.clock_min.unwrap();
        app.state.clock_min = Some(minute - 60);
        assert!(app.passed(0.0), "a one-hour correction changes the clock even at the same minute");
        assert!(app.state.clock_min.unwrap() >= minute);
        app.state.screen = Screen::Asleep;
        assert_eq!(app.wake_in(), None, "a sleeping screen needs no clock refresh");
    }

    /// Every notification's icon is baked at the size notifications draw
    /// it (text::icon panics on one that is not): those the screens name,
    /// and the settings' categories', which their rows' notifications show.
    #[test]
    fn notification_icons_are_baked() {
        let mut names: Vec<String> = crate::model::SETTINGS.iter().map(|c| c.icon.to_owned()).collect();
        for file in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/screens")).unwrap() {
            let code = std::fs::read_to_string(file.unwrap().path()).unwrap();
            names.extend(code.split("Art::Icon(\"").skip(1).map(|rest| rest.split('"').next().unwrap().to_owned()));
        }
        for name in names {
            assert!(crate::text::ICON_KEYS.contains(&(name.as_str(), I_L)), "{name} is not baked at {I_L} px");
        }
    }

    /// Each text the screens say in their language has its English in
    /// en.js (lang.rs), so a key off by a letter does not stay Polish.
    #[test]
    fn translated_texts_have_their_english() {
        for file in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/screens")).unwrap() {
            let code = std::fs::read_to_string(file.unwrap().path()).unwrap();
            for call in ["tr(\"", "trf(\""] {
                for key in code.split(call).skip(1).map(|rest| rest.split('"').next().unwrap()) {
                    assert!(crate::lang::EN.iter().any(|&(pl, _)| pl == key), "no English for {key:?}");
                }
            }
        }
    }

    /// The system menu's icons, Wi-Fi's on and off too, are baked at the
    /// size of its rows.
    #[test]
    fn system_menu_icons_are_baked() {
        let code = include_str!("sysmenu.rs");
        let names = code.split("row(\"").skip(1).map(|rest| rest.split('"').next().unwrap()).chain(["wifi", "wifiOff"]);
        for name in names {
            assert!(crate::text::ICON_KEYS.contains(&(name, ui::I_M)), "{name} is not baked at {} px", ui::I_M);
        }
    }

    /// The system menu over Start on a console with a game host (its own run) but no game: B
    /// closes it where it was, as Wi-Fi and the pads lead to the console's own screens, rather
    /// than to a game that is not there (on the TrimUI B left an empty game screen). Over a
    /// paused game, B goes back to it.
    #[test]
    fn system_menu_without_a_game_closes_where_it_was() {
        let mut s = State::daily();
        (s.host, s.playing, s.screen) = (true, None, Screen::Home);
        input(&mut s, Action::Guide);
        assert_eq!(s.sys_menu, Some(0));
        input(&mut s, Action::Down);
        input(&mut s, Action::Back);
        assert_eq!((s.sys_menu, s.screen), (None, Screen::Home));
        input(&mut s, Action::Guide);
        input(&mut s, Action::Guide);
        assert_eq!((s.sys_menu, s.screen), (None, Screen::Home), "the button closes it too");
        s.playing = Some(crate::model::Playing { sys: "nes", title: "Test", seed: 0, at: "1 min".into(), frame: None, dir: None });
        s.screen = Screen::InGame;
        s.sys_menu = Some(0);
        input(&mut s, Action::Back);
        assert_eq!((s.sys_menu, s.screen), (None, Screen::Play), "over a paused game, back to it");
    }

    /// With no USB drive mode (the console's own run), Start with no games
    /// and step 4 offer the card and the WebUI, not a cable that leads
    /// nowhere.
    #[test]
    fn no_usb_drive_offers_the_card_and_the_webui() {
        let mut s = State::daily();
        (s.usb_disk, s.empty, s.screen, s.home_idx) = (false, true, Screen::Home, 0);
        input(&mut s, Action::Accept);
        assert_eq!(s.screen, Screen::GamesSd);
        (s.screen, s.focus) = (Screen::Games, 1);
        input(&mut s, Action::Accept);
        assert_eq!(s.screen, Screen::Webpanel);
    }

    /// Rozdzielczość asks before switching, and once switched, whether to
    /// keep it: no answer in RES_KEEP seconds goes back to the one before
    /// (a TV that shows nothing in it). The try is marked on the card
    /// (resolution.try), as the console's frontend starts again in it.
    #[test]
    fn a_resolution_is_asked_and_kept_or_undone() {
        let dir = std::env::temp_dir().join(format!("solui-res-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = App::new(Path::new("/nonexistent"), State::daily());
        app.keep_settings(&dir);
        let s = &mut app.state;
        let at = |id| crate::model::SETTINGS[0].opts.iter().position(|o| o.id == id).unwrap();
        (s.screen, s.set_idx, s.in_page, s.set_opt) = (Screen::Settings, 0, true, at("video.resolution"));
        app.input(Action::Right);
        let res = |app: &App| (app.state.modal, app.state.setting("video.resolution"));
        assert_eq!(res(&app), (Some(Modal::ResChange), Some(0)), "asked, not switched");
        app.input(Action::Up);
        app.input(Action::Accept);
        assert_eq!(res(&app), (Some(Modal::ResKeep), Some(1)));
        assert!(dir.join("resolution.try").exists(), "marked across the restart");
        let temporary = |e: std::io::Result<std::fs::DirEntry>| e.unwrap().file_name().to_string_lossy().ends_with(".tmp");
        assert!(!std::fs::read_dir(&dir).unwrap().any(temporary), "the mark is written whole, through a temporary file");
        app.passed(crate::model::RES_KEEP + 0.1);
        assert_eq!(res(&app), (None, Some(0)), "back unless kept");
        assert!(!dir.join("resolution.try").exists());

        // Started again in it, as the console's: asked to keep it, and kept.
        std::fs::write(dir.join("resolution.try"), b"").unwrap();
        let mut app = App::new(Path::new("/nonexistent"), State::daily());
        app.keep_settings(&dir);
        assert_eq!(app.state.modal, Some(Modal::ResKeep));
        app.input(Action::Accept);
        app.passed(crate::model::RES_KEEP + 1.0);
        assert_eq!((app.state.modal, app.state.res_left), (None, None));
        assert!(!dir.join("resolution.try").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Five idle minutes in the menus on the console: the screen dims
    /// (DIM_AFTER), its message moves each minute, and a button only brings
    /// it back. The pairing screens never fall asleep, which would stop the
    /// search for a pad: their hints come after a minute, dimmed after ten.
    #[test]
    fn idle_menus_dim_and_pairing_never_sleeps() {
        let mut app = App::new(Path::new("/nonexistent"), State::daily());
        app.state.console = true;
        app.passed(DIM_AFTER - 1.0);
        assert!(!app.state.dimmed);
        app.passed(2.0);
        let pos = app.state.dim_pos;
        assert!(app.state.dimmed);
        app.passed(60.0);
        assert_eq!(app.state.dim_pos, pos + 1, "the message moves each minute");
        let idx = app.state.home_idx;
        app.input(Action::Right);
        assert_eq!((app.state.dimmed, app.state.home_idx), (false, idx), "the press only brings the screen back");

        go(&mut app.state, Screen::PairLost);
        app.passed(PAIR_HINTS_AFTER);
        assert!(app.state.pair_hints && !app.state.pair_dim);
        app.passed(PAIR_DIM_AFTER);
        assert!(app.state.pair_dim);
        app.passed(2.0 * 3600.0);
        assert_eq!(app.state.screen, Screen::PairLost, "asleep, nothing would look for a pad");
    }

    /// Woken with no press (a pad connecting back), the console counts as
    /// touched rather than fall straight back asleep; a game's menu, which
    /// the host waits on without counting, sleeps when idle like the rest.
    #[test]
    fn waking_counts_as_touched() {
        let mut s = State::daily();
        (s.console, s.screen) = (true, Screen::InGame);
        assert!(sleeps(&s), "the game's menu");
        s.idle = 2.0 * 3600.0;
        sleep_now(&mut s);
        assert_eq!(s.screen, Screen::Asleep);
        wake(&mut s);
        assert_eq!((s.screen, s.idle, s.dimmed), (Screen::InGame, 0.0, false));
    }

    /// What the menu asked of the game host since the last look, in order.
    fn sent(s: &mut State) -> Vec<crate::model::HostCmd> {
        s.host_cmds.drain(..).collect()
    }

    fn a_game() -> crate::model::Play {
        crate::model::Play {
            sys: "snes",
            title: "Super Mario World",
            file: PathBuf::from("/nonexistent/game.sfc"),
            letters: false,
            start: crate::model::Start::Fresh,
            scale: "fit",
            aspect: "native",
            background: "black",
            shader: "sharp",
            edges: 100.0,
            quick_resume: true,
            pal_60: false,
            rumble: true,
            sleep_after: None,
            players: 2,
            perf: false,
            english: false,
            states: true,
            ra_notify: true,
        }
    }

    fn a_menu() -> crate::model::GameMenu {
        crate::model::GameMenu {
            frame: PathBuf::from("/nonexistent/frame.ppm"),
            size: (256, 224),
            dir: PathBuf::from("/nonexistent/saves"),
            played: 3 * 3600,
            discs: None,
        }
    }

    #[test]
    fn a_disc_is_selected_with_arrows_and_changed_only_on_confirmation_from_the_host() {
        use crate::model::{GameMenu, HostCmd};
        let mut state = State::daily();
        state.host = true;
        let mut app = App::new(Path::new("/nonexistent"), state);
        app.menu(&a_game(), GameMenu { discs: Some((1, 3)), ..a_menu() });
        app.state.ig.idx = ingame::ROW_DISC;
        app.input(Action::Left);
        assert_eq!(app.state.ig.selected_disc, 3);
        assert_eq!(app.take_host(), None);
        app.input(Action::Accept);
        assert_eq!(app.take_host(), Some(HostCmd::Disc(3)));
        app.disc_changed(3, false);
        assert_eq!(app.state.ig.selected_disc, 1);
        assert_eq!(app.state.ig.discs, Some((1, 3)));
        app.input(Action::Right);
        app.input(Action::Accept);
        assert_eq!(app.take_host(), Some(HostCmd::Disc(2)));
        app.disc_changed(2, true);
        assert_eq!(app.state.ig.discs, Some((2, 3)));
        app.input(Action::Down);
        app.input(Action::Accept);
        assert_eq!(app.state.screen, Screen::Asleep);
        app.menu(&a_game(), a_menu());
        assert_eq!(app.state.ig.discs, None);
    }

    /// The game host holds the display for as long as the game runs; the UI's clocks do not run
    /// meanwhile, so coming back to the menu or Start with the length of the game as the time
    /// passed neither puts the console to sleep, nor dims it, nor ages the notification the return
    /// puts up before it is drawn. The pass after counts as ever.
    #[test]
    fn a_long_game_is_no_idle_time_when_the_host_gives_the_display_back() {
        let console = || {
            let mut app = App::new(Path::new("/nonexistent"), State::daily());
            app.state.console = true;
            app.state.set_setting("system.sleep", 0);
            app
        };
        let game = a_game();
        let long = 3.0 * 3600.0;

        // Pressing the Xbox button for the game's menu after a session longer than the idle time.
        let mut app = console();
        app.state.screen = Screen::Play;
        app.state.idle = DIM_AFTER + 1.0;
        app.state.dimmed = true;
        app.menu(&game, a_menu());
        assert_eq!((app.state.idle, app.state.dimmed), (0.0, false), "back counts as touched");
        app.passed(long);
        assert_eq!((app.state.screen, app.state.dimmed), (Screen::InGame, false), "neither asleep nor dimmed");
        assert!(app.state.idle <= BACK_PASS);
        app.passed(DIM_AFTER);
        assert!(app.state.dimmed, "the time after that counts in full");
        app.passed(sleep_after(&app.state).unwrap());
        assert_eq!(app.state.screen, Screen::Asleep);

        // The game ended: the notification of its return is still up when it is first drawn.
        let mut app = console();
        app.state.screen = Screen::Play;
        app.state.idle = DIM_AFTER + 1.0;
        app.state.dimmed = true;
        app.played(&game, false);
        app.passed(long);
        assert_eq!((app.state.screen, app.state.dimmed), (Screen::Home, false));
        assert!(app.state.toast.is_some() && app.state.toast_clock < TOAST_SHOWN, "the notification is still there");
        app.passed(TOAST_SHOWN + TOAST_CLOSING);
        assert!(app.state.toast.is_none(), "then it goes by the clock");
    }

    /// Presses handled before the frame loop looks at what the menu asked (a state saved for up to half
    /// a second holds it) are all asked of the game host, in order: a state saved and back to the game
    /// is both, and a shader, a speed and the counter changed in a row are each told.
    #[test]
    fn the_game_menu_asks_the_host_for_every_press_in_order() {
        use crate::model::{HostCmd, Ig, Playing};
        let playing = Playing { sys: "snes", title: "Super Mario World", seed: 0, at: "1 h".into(), frame: None, dir: None };
        let mut state = State::daily();
        (state.host, state.screen, state.playing) = (true, Screen::InGame, Some(playing));
        let mut app = App::new(Path::new("/nonexistent"), state);
        app.state.ig = Ig { idx: 1, ..Ig::default() };
        app.input(Action::Accept);
        app.input(Action::Back);
        assert_eq!(app.state.screen, Screen::Play);
        assert_eq!((app.take_host(), app.take_host(), app.take_host()), (Some(HostCmd::Save), Some(HostCmd::Resume), None));

        app.state.ig = Ig { idx: crate::screens::ingame::ROW_SHADER, ..Ig::default() };
        go(&mut app.state, Screen::InGame);
        app.input(Action::Accept);
        app.state.ig.idx = crate::screens::ingame::ROW_SPEED;
        app.input(Action::Right);
        app.state.ig.idx = crate::screens::ingame::ROW_PERF;
        app.input(Action::Accept);
        let asked: Vec<HostCmd> = std::iter::from_fn(|| app.take_host()).collect();
        assert_eq!(asked, [HostCmd::Shader("upscale"), HostCmd::Speed("2"), HostCmd::Perf(true)]);
    }

    /// Idle as long as Settings say, the console falls asleep in the pass that finds it so: the
    /// handheld suspends and the TV's pads are let go of there and then, as no timer is left to
    /// ask for another pass while it sleeps.
    #[test]
    fn falling_asleep_from_idleness_suspends_and_lets_go_of_the_pads_at_once() {
        let mut app = App::new(Path::new("/nonexistent"), State::daily());
        app.state.console = true;
        app.state.set_setting("system.sleep", 0);
        let after = sleep_after(&app.state).unwrap();
        app.passed(after - 1.0);
        assert!(app.asleep_at.is_none());
        app.passed(2.0);
        assert_eq!(app.state.screen, Screen::Asleep);
        assert!(app.asleep_at.is_some(), "the pads are let go of");
        assert_eq!(app.wake_in(), None, "nothing would ask for another pass");

        let mut app = App::new(Path::new("/nonexistent"), State::daily());
        app.use_device(&crate::device::Device::of_board("tsp", true));
        app.state.console = true;
        app.state.set_setting("system.sleep", 0);
        assert_eq!(sleep_after(&app.state), Some(after));
        app.passed(after + 1.0);
        assert_eq!(app.state.screen, Screen::Asleep);
        assert!(app.suspended, "the handheld is suspended");
        assert!(!app.hardware_of().and_then(|hw| hw.simulated()).unwrap().screen_on);
    }

    /// The console's own says nothing it could not read, not the mockup's
    /// numbers: the card's space, the system's version.
    #[test]
    fn the_console_says_nothing_it_could_not_read() {
        let mut s = State::daily();
        (s.console, s.version) = (true, None);
        let all = || crate::model::SETTINGS.iter().flat_map(|c| c.opts.iter());
        let value = |id: &str| all().find(|o| o.id == id).map(|o| (o.value)(&s)).unwrap();
        assert_eq!((value("games.space"), value("net.version")), (String::new(), String::new()));
    }

    /// The game's menu: Uśpij puts the console to sleep on it; Zapisz stan
    /// always adds a state, a game keeps them all; Wczytaj stan shows the
    /// newest four (FEATURED_STATES) and Starsze stany, which opens the rest.
    #[test]
    fn the_game_menu_sleeps_and_keeps_every_state() {
        use crate::model::{FEATURED_STATES, Ig, Playing, SaveKind};
        let playing = || Playing { sys: "snes", title: "Super Mario World", seed: 0, at: "1 h".into(), frame: None, dir: None };
        let mut s = State::daily();
        let sleep = crate::screens::ingame::ROW_SLEEP;
        (s.screen, s.playing, s.ig) = (Screen::InGame, Some(playing()), Ig { idx: sleep, ..Ig::default() });
        input(&mut s, Action::Accept);
        assert_eq!((s.screen, s.wake_to), (Screen::Asleep, Screen::InGame));

        // Wygląd obrazu steps through the four shaders with A, Right, Left
        // and notifies the running game host without closing the menu.
        let mut s = State::daily();
        let shader = crate::screens::ingame::ROW_SHADER;
        (s.host, s.screen, s.playing, s.ig) = (true, Screen::InGame, Some(playing()), Ig { idx: shader, ..Ig::default() });
        input(&mut s, Action::Accept);
        assert_eq!((s.setting("video.shader"), sent(&mut s), s.screen), (Some(1), vec![crate::model::HostCmd::Shader("upscale")], Screen::InGame));
        input(&mut s, Action::Right);
        assert_eq!((s.setting("video.shader"), sent(&mut s)), (Some(2), vec![crate::model::HostCmd::Shader("crt")]));
        input(&mut s, Action::Right);
        assert_eq!((s.setting("video.shader"), sent(&mut s)), (Some(3), vec![crate::model::HostCmd::Shader("lcd")]));
        input(&mut s, Action::Left);
        assert_eq!((s.setting("video.shader"), sent(&mut s)), (Some(2), vec![crate::model::HostCmd::Shader("crt")]));

        let mut s = State::daily();
        (s.screen, s.playing, s.ig) = (Screen::InGame, Some(playing()), Ig { idx: 1, ..Ig::default() });
        let states = |s: &State| s.saves("snes", "Super Mario World").iter().filter(|x| matches!(x.kind, SaveKind::State(_))).count();
        for _ in 0..5 {
            input(&mut s, Action::Accept);
        }
        assert_eq!(states(&s), 7, "every one kept");
        input(&mut s, Action::Down);
        input(&mut s, Action::Accept);
        for _ in 0..9 {
            input(&mut s, Action::Down);
        }
        assert_eq!((s.ig.load, s.ig.older, s.ig.li), (true, false, FEATURED_STATES), "the newest, then Starsze stany");
        input(&mut s, Action::Accept);
        assert_eq!((s.ig.older, s.ig.li), (true, 0));
        input(&mut s, Action::Down);
        input(&mut s, Action::Down);
        input(&mut s, Action::Down);
        assert_eq!(s.ig.li, 2, "three older ones");
        input(&mut s, Action::Accept);
        assert_eq!(s.screen, Screen::Play, "the oldest loaded");
    }

    /// The Xbox button with LB in a game saves a new state without the menu, said in a
    /// notification (on the console the game host saves it); none in hardcore.
    #[test]
    fn the_xbox_button_with_lb_saves_a_state_in_the_game() {
        use crate::model::{Playing, SaveKind};
        let playing = || Playing { sys: "snes", title: "Super Mario World", seed: 0, at: "1 h".into(), frame: None, dir: None };
        let states = |s: &State| s.saves("snes", "Super Mario World").iter().filter(|x| matches!(x.kind, SaveKind::State(_))).count();
        let mut s = State::daily();
        (s.screen, s.playing) = (Screen::Play, Some(playing()));
        let before = states(&s);
        input(&mut s, Action::QuickSave);
        input(&mut s, Action::QuickSave);
        assert_eq!((states(&s), s.screen), (before + 2, Screen::Play), "a state each press, the game goes on");
        assert_eq!(s.toast.as_ref().map(|t| t.title.as_str()), Some("Stan 3 zapisany"));
        s.set_setting("ra.mode", 1);
        input(&mut s, Action::QuickSave);
        assert_eq!(states(&s), before + 2, "hardcore: no states");
    }

    /// Przyspieszenie steps through the speeds and Licznik wydajności switches, each telling the
    /// running game host with the menu still open; the counter stays a setting, the speed does not
    /// outlive the game.
    #[test]
    fn the_game_menu_speeds_the_game_up_and_shows_the_counter() {
        use crate::model::{HostCmd, Ig, Launch, Playing};
        let playing = || Playing { sys: "snes", title: "Super Mario World", seed: 0, at: "1 h".into(), frame: None, dir: None };
        let mut s = State::daily();
        let speed = crate::screens::ingame::ROW_SPEED;
        (s.host, s.screen, s.playing, s.ig) = (true, Screen::InGame, Some(playing()), Ig { idx: speed, ..Ig::default() });
        input(&mut s, Action::Accept);
        assert_eq!((s.speed, sent(&mut s), s.screen), (1, vec![HostCmd::Speed("2")], Screen::InGame));
        input(&mut s, Action::Right);
        input(&mut s, Action::Right);
        assert_eq!((s.speed, sent(&mut s)), (3, vec![HostCmd::Speed("4"), HostCmd::Speed("max")]), "each press is told");
        input(&mut s, Action::Right);
        assert_eq!((s.speed, sent(&mut s)), (0, vec![HostCmd::Speed("1")]), "round to the game's own");
        input(&mut s, Action::Left);
        assert_eq!((s.speed, sent(&mut s)), (3, vec![HostCmd::Speed("max")]));

        input(&mut s, Action::Down);
        assert_eq!(s.ig.idx, crate::screens::ingame::ROW_PERF);
        input(&mut s, Action::Accept);
        assert_eq!((s.setting("video.perf"), sent(&mut s), s.screen), (Some(1), vec![HostCmd::Perf(true)], Screen::InGame));
        input(&mut s, Action::Left);
        assert_eq!((s.setting("video.perf"), sent(&mut s)), (Some(0), vec![HostCmd::Perf(false)]));

        // The corner while it runs: the badge of a fast game, and the counter when it is on.
        assert_eq!(crate::screens::ingame::fast(0), None);
        assert_eq!(crate::screens::ingame::fast(3), Some("Bez limitu"));

        // The next game starts at its own speed, the counter as it was set.
        s.set_setting("video.perf", 1);
        crate::screens::ingame::play(&mut s, Launch { sys: "snes", title: "Super Mario World", qr: false, seed: 0, ms: 0, state: None });
        assert_eq!((s.speed, s.setting("video.perf")), (0, Some(1)));
        assert_eq!(HostCmd::Speed("4").line(), "speed\t4");
        assert_eq!(HostCmd::Perf(true).line(), "perf\t1");
    }

    /// A game's page lists every save in a window of five around the focus,
    /// however many states the game keeps.
    #[test]
    fn a_game_page_windows_many_saves() {
        use crate::model::{Save, SaveKind};
        let mut app = App::new(Path::new("/nonexistent"), State::daily());
        for n in 3..8 {
            app.state.saves_of("snes", "Super Mario World").push(Save { at: "1 h".into(), ..Save::new(SaveKind::State(n)) });
        }
        crate::screens::game::open(&mut app.state, "snes", "Super Mario World", Screen::Home);
        app.input(Action::NextTab);
        for _ in 0..8 {
            app.input(Action::Down);
        }
        let dump = app.dump();
        let rows = dump.matches("\"cls\": \"row\"").count() + dump.matches("\"cls\": \"row is-").count();
        assert_eq!(rows, 5, "nine saves, five rows drawn");
        assert!(dump.contains("\"cls\": \"row is-focus"));
    }

    /// A game's page with a Quick Resume offers to start over (Menu), asked
    /// first as leaving the game will replace the Quick Resume; it starts
    /// from the title screen.
    #[test]
    fn a_game_page_starts_over_when_asked() {
        let mut s = State::daily();
        crate::screens::game::open(&mut s, "snes", "Super Mario World", Screen::Home);
        input(&mut s, Action::Menu);
        assert_eq!((s.modal, s.focus), (Some(Modal::GameFresh), 1), "Zostaw in focus");
        input(&mut s, Action::Up);
        input(&mut s, Action::Accept);
        assert_eq!((s.screen, s.launch.map(|l| (l.qr, l.state))), (Screen::Launch, Some((false, None))));
    }

    /// Wi-Fi opened from its settings row comes back to that row, not to
    /// the list of Settings, as the web panel does.
    #[test]
    fn wifi_goes_back_to_its_settings_row() {
        let mut s = State::daily();
        let c = crate::model::SETTINGS.iter().position(|c| c.name == "Sieć i aktualizacje").unwrap();
        let o = crate::model::SETTINGS[c].opts.iter().position(|o| o.id == "net.wifi").unwrap();
        (s.screen, s.set_idx, s.in_page, s.set_opt) = (Screen::Settings, c, true, o);
        input(&mut s, Action::Accept);
        assert_eq!(s.screen, Screen::Wifi);
        input(&mut s, Action::Back);
        assert_eq!((s.screen, s.set_idx, s.in_page, s.set_opt), (Screen::Settings, c, true, o));
    }

    /// B gives up joining a network: back to the password, kept to be put
    /// right, instead of a minute with no button taken.
    #[test]
    fn b_gives_up_joining() {
        let mut s = State::daily();
        (s.screen, s.wifi_step, s.wifi_sel, s.wifi_pass) = (Screen::Wifi, crate::model::WifiStep::Pass, 0, "zlehaslo".into());
        input(&mut s, Action::Menu);
        assert_eq!(s.wifi_step, crate::model::WifiStep::Join);
        input(&mut s, Action::Back);
        assert_eq!((s.wifi_step, s.wifi_pass.as_str(), s.timer), (crate::model::WifiStep::Pass, "zlehaslo", None));
    }

    /// The Telewizor page asks the TV again on the console's own run while
    /// none has answered: it may have been off or on another input at the
    /// start, which left its rows unavailable until a restart.
    #[test]
    fn the_tv_page_asks_the_tv_again() {
        let mut s = State::daily();
        let tv = crate::model::SETTINGS.iter().position(|c| c.name == "Telewizor").unwrap();
        (s.console, s.cec, s.screen, s.set_idx, s.in_page) = (true, false, Screen::Settings, tv - 1, false);
        input(&mut s, Action::Down);
        assert_eq!(s.net_asks, [NetAsk::Cec(Cec::Status)]);
        // A on a row it left unavailable, its CEC perhaps just turned on.
        input(&mut s, Action::Accept);
        s.net_asks.clear();
        input(&mut s, Action::Accept);
        assert_eq!(s.net_asks, [NetAsk::Cec(Cec::Status)]);
        // Back to Settings by LB and RB, the page as it was left.
        s.net_asks.clear();
        (s.in_page, s.screen) = (false, Screen::Home);
        input(&mut s, Action::NextTab);
        input(&mut s, Action::NextTab);
        assert_eq!((s.screen, s.net_asks.clone()), (Screen::Settings, vec![NetAsk::Cec(Cec::Status)]));
        s.net_asks.clear();
        s.cec = true;
        input(&mut s, Action::Accept);
        assert!(s.net_asks.is_empty(), "one that answered is not asked again");
    }

    /// Wyślij teraz with no cloud and nothing waiting links a cloud, as
    /// Chmura does, rather than do nothing.
    #[test]
    fn send_now_without_a_cloud_links_one() {
        let mut s = State::daily();
        let c = crate::model::SETTINGS.iter().position(|c| c.name == "Zapisy i chmura").unwrap();
        let o = crate::model::SETTINGS[c].opts.iter().position(|o| o.id == "saves.send-now").unwrap();
        (s.cloud, s.ra_queue, s.screen, s.set_idx, s.in_page, s.set_opt) = (None, 0, Screen::Settings, c, true, o);
        input(&mut s, Action::Accept);
        assert_eq!(s.screen, Screen::CloudLink);
    }

    /// A browser uploading through the web panel keeps the console awake:
    /// what it does counts as use, so idle sleep does not stop the panel
    /// in the middle of a file.
    #[test]
    fn an_upload_keeps_the_console_awake() {
        let mut s = State::daily();
        (s.console, s.screen, s.wifi_net) = (true, Screen::Webpanel, Some("Dom".into()));
        let after = sleep_after(&s).unwrap();
        s.idle = after - 1.0;
        network::heard(&mut s, crate::net::Heard::Web(crate::net::Web::Progress(40)));
        assert_eq!(s.idle, 0.0);
        s.idle = after - 1.0;
        network::heard(&mut s, crate::net::Heard::Web(crate::net::Web::Ended));
        assert_eq!(s.idle, after - 1.0, "the panel stopping is no one's doing");
    }

    /// B on the web panel goes back where it was opened: Start with no
    /// games, the step of the games with the WebUI in focus, or its settings
    /// row, past the Wi-Fi joined on the way.
    #[test]
    fn the_web_panel_goes_back_where_it_was_opened() {
        let mut s = State::daily();
        (s.usb_disk, s.empty, s.screen, s.home_idx) = (false, true, Screen::Home, 1);
        input(&mut s, Action::Accept);
        assert_eq!(s.screen, Screen::Webpanel);
        input(&mut s, Action::Back);
        assert_eq!(s.screen, Screen::Home);

        (s.setup_done, s.screen, s.focus) = (false, Screen::Games, 1);
        input(&mut s, Action::Accept);
        input(&mut s, Action::Back);
        assert_eq!((s.screen, s.focus, s.setup_done), (Screen::Games, 1, false));

        s.setup_done = true;
        let net = crate::model::SETTINGS.iter().position(|c| c.name == "Sieć i aktualizacje").unwrap();
        (s.screen, s.set_idx, s.in_page, s.set_opt, s.wifi_net) = (Screen::Settings, net, true, 0, None);
        input(&mut s, Action::Accept);
        assert_eq!(s.screen, Screen::Webpanel);
        input(&mut s, Action::Accept);
        assert_eq!(s.screen, Screen::Wifi);
        input(&mut s, Action::Back);
        assert_eq!(s.screen, Screen::Webpanel);
        input(&mut s, Action::Back);
        assert_eq!((s.screen, s.set_idx, s.in_page, s.set_opt), (Screen::Settings, net, true, 0));
    }

    /// Games through the SD card power the console's own off for real, as
    /// the screen says, rather than leave it running behind a dark screen
    /// with the card in use; the mockup's only shows it.
    #[test]
    fn the_sd_card_way_powers_off() {
        let mut s = State::daily();
        (s.console, s.screen) = (true, Screen::GamesSd);
        input(&mut s, Action::Accept);
        assert_eq!((s.screen, s.power), (Screen::GamesSdOff, Some(crate::model::Power::Off)));
        let mut s = State::daily();
        s.screen = Screen::GamesSd;
        input(&mut s, Action::Accept);
        assert_eq!((s.screen, s.power), (Screen::GamesSdOff, None));
    }

    /// Skalowanie, Proporcje and Tło live in Settings › Obraz alone; stepping
    /// one there tells a game waiting in the host all three.
    #[test]
    fn the_picture_settings_reach_a_waiting_game() {
        let mut s = State::daily();
        let at = |id| crate::model::SETTINGS[0].opts.iter().position(|o| o.id == id).unwrap();
        (s.host, s.screen, s.set_idx, s.in_page, s.set_opt) = (true, Screen::Settings, 0, true, at("video.aspect"));
        let picture = |size, aspect, background| vec![crate::model::HostCmd::Picture(size, aspect, background)];
        input(&mut s, Action::Right);
        assert_eq!((s.setting("video.aspect"), sent(&mut s)), (Some(1), picture("pixel", "square", "black")));
        s.set_opt = at("video.background");
        input(&mut s, Action::Left);
        assert_eq!(sent(&mut s), picture("pixel", "square", "blur"));
        s.set_opt = at("video.scaling");
        input(&mut s, Action::Left);
        assert_eq!(sent(&mut s), picture("6x", "square", "blur"));
    }

    /// Settings › Obraz › Krawędzie ekranu opens the calibration: A keeps
    /// the new size and comes back to the row, B comes back without it.
    #[test]
    fn edges_from_settings() {
        let mut s = State::daily();
        let edges = crate::model::SETTINGS[0].opts.iter().position(|o| o.id == "video.edges").unwrap();
        (s.screen, s.set_idx, s.in_page, s.set_opt, s.cal) = (Screen::Settings, 0, true, edges, 100.0);
        input(&mut s, Action::Accept);
        assert_eq!(s.screen, Screen::EdgesFit);
        input(&mut s, Action::Left);
        input(&mut s, Action::Accept);
        assert_eq!((s.screen, s.in_page, s.set_opt, s.cal), (Screen::Settings, true, edges, 99.5));
        input(&mut s, Action::Accept);
        input(&mut s, Action::Left);
        input(&mut s, Action::Back);
        assert_eq!((s.screen, s.set_opt, s.cal), (Screen::Settings, edges, 99.5));
    }

    /// A screen updated in place press after press, and one brought back
    /// from the views kept aside, is laid out as one built anew.
    #[test]
    fn updated_screens_are_as_built_anew() {
        use Action::*;
        let mut app = App::new(Path::new("/nonexistent"), State::daily());
        app.timers = false;
        let walk = [
            NextTab, Down, Down, PrevTab, Right, Right, NextTab, Accept, Down, Right, Back, Right, NextTab, Down, Down,
            Accept, Down, Back, PrevTab, PrevTab, Menu, NextTab, NextTab, Back, Down, Left,
        ];
        for a in walk {
            app.input(a);
            while app.motions.step(10.0) {}
            let (mut fresh, mut spare) = (Tree::new(), Tree::new());
            build(&mut spare, &app.state);
            fresh.update(&mut spare);
            assert_eq!(app.dump(), ui::dump(&fresh, &app.motions), "after {a:?}, on {:?}", app.state.screen);
        }
    }

    #[test]
    fn wired_pad_at_first_boot_and_mixed_controller_hints() {
        let mut app = App::new(Path::new("/nonexistent"), State::fresh());
        app.state.console = true;
        let ds = crate::input::Seat { id: "ps5", label: "DualSense" };
        let xbox = crate::input::Seat { id: "x", label: "Xbox Wireless Controller" };
        app.pads_now(1, [Some(ds), None, None, None]);
        setup::then(&mut app.state, Then::Boot);
        assert_eq!(app.state.screen, Screen::PairDone);
        assert!(players::playstation(&app.state));
        app.input(Action::Accept);
        assert_eq!(app.state.screen, Screen::Lang);
        app.pads_now(2, [Some(ds), Some(xbox), None, None]);
        app.state.pressed_by = Some("x".into());
        assert!(!players::playstation(&app.state));
        app.state.pressed_by = Some("ps5".into());
        assert!(players::playstation(&app.state));
        app.pads_now(1, [Some(xbox), None, None, None]);
        assert!(!players::playstation(&app.state));
    }

    /// No pad back by the end of the grace: the screen of a lost pad, which
    /// pairs one too; the pad back takes it to Start, said once, and its
    /// pairing heard after that changes nothing.
    #[test]
    fn no_pad_after_the_start_asks_for_one() {
        let mut app = App::new(Path::new("/nonexistent"), State::daily());
        app.state.console = true;
        app.pads_now(0, Default::default());
        assert_eq!(app.state.screen, Screen::Home);
        app.pads_grace = Some(std::time::Instant::now() - std::time::Duration::from_secs_f32(PAD_GRACE + 1.0));
        app.passed(0.1);
        assert_eq!((app.state.screen, app.state.lost, pairing_open(&app.state)), (Screen::PairLost, true, true));
        let pad = crate::input::Seat { id: "aa", label: "Xbox Wireless Controller" };
        app.pads_now(1, [Some(pad), None, None, None]);
        setup::pair_ok(&mut app.state);
        let s = &app.state;
        let said: Vec<&str> = s.toast.iter().chain(&s.toasts).map(|t| t.sub.as_str()).collect();
        assert_eq!((s.screen, said), (Screen::Home, vec!["Gracz 1"]));
    }

    /// The TV's remote with no pad: OK leaves the lost pad's screen for
    /// Start, and B closes Pad rozłączony; a pad's press does neither.
    #[test]
    fn the_remote_goes_on_without_a_pad() {
        let mut s = State::daily();
        (s.console, s.screen, s.lost) = (true, Screen::PairLost, true);
        input(&mut s, Action::Accept);
        assert_eq!((s.screen, s.lost), (Screen::Home, false));
        s.modal = Some(Modal::PadOff);
        s.pressed_by = Some("aa".into());
        input(&mut s, Action::Back);
        assert_eq!(s.modal, Some(Modal::PadOff));
        s.pressed_by = None;
        input(&mut s, Action::Back);
        assert_eq!(s.modal, None);
    }
}
