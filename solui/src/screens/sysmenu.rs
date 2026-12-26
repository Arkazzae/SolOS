//! The system menu (sysMenuHtml in makieta.js): the Xbox button outside a
//! game opens the console's menu over whatever is on screen, as the game's
//! menu is over the game. B or the button closes it where it was opened;
//! holding the button still puts the console to sleep. It has only what is
//! elsewhere already: the game played last, Start, Wi-Fi, the pads, whose profile it is
//! when there are two or more, sleep, restart and power off; until the first setup is done, the
//! last three.

use crate::input::Action;
use crate::model::{self, Modal, Screen, State, tr, trf};
use crate::screens::common::*;
use crate::screens::ingame::{Row, Value, menu_hint, menu_list, veil};
use crate::screens::{go, home, network, sleep_now};
use crate::ui::*;

/// What a row does.
enum Act {
    Play,
    Resume,
    Start,
    Wifi,
    Pads,
    Party,
    Profiles,
    Sleep,
    Ask(Modal),
}

/// The menu's rows (sysRows), what each does.
fn rows(s: &State) -> Vec<(Row, Act)> {
    let row = |icon, title, value, help: String| Row { icon, title: tr(title), value, help, off: false };
    let mut rows = Vec::new();
    // The game by name at the right, its console and how long it has been played under the list.
    let played = |sys, at: &str| format!("{} · {}", model::system_by_id(sys).short, trf("Grano {0}", &[at]));
    if let Some(p) = s.playing.as_ref().filter(|_| s.host) {
        rows.push((row("play", "Graj dalej", Value::Text(p.title.to_owned()), played(p.sys, &p.at)), Act::Resume));
    } else if let Some(r) = home::last_played(s).filter(|_| s.setup_done) {
        rows.push((row("play", "Graj dalej", Value::Text(r.title.to_owned()), played(r.sys, r.play)), Act::Play));
    }
    if s.setup_done {
        if s.screen != Screen::Home {
            rows.push((row("grid", "Start", Value::None, tr("Ostatnie gry i konsole").into()), Act::Start));
        }
        // The console's network as it is (sold wifi status); the mockup's radio comes on to fetch.
        let (icon, help) = match (&s.wifi_net, s.net, s.wifi_ip.is_some()) {
            (None, ..) => ("wifiOff", tr("Nie wybrano sieci").into()),
            (Some(net), false, _) => ("wifi", trf("{0} · włącza się na czas pobierania", &[net])),
            (Some(net), true, true) => ("wifi", trf("{0} · połączono", &[net])),
            (Some(net), true, false) => ("wifiOff", trf("{0} · bez połączenia", &[net])),
        };
        rows.push((row(icon, "Wi-Fi", Value::Next(s.wifi_net.clone().unwrap_or_default()), help), Act::Wifi));
        let pads = super::players(s);
        if s.handheld || over_game(s) {
            rows.push((row("padLine", "Pady i gracze", Value::Next(pads.clone()), pads), Act::Pads));
        } else {
            let help = tr("Sparuj do czterech padów i wybierz kolejność graczy.");
            rows.push((row("padLine", "Tryb imprezy", Value::Next(pads), help.into()), Act::Party));
        }
        // Whose it is, with two profiles or more; it opens their list.
        if let Some(whose) = s.profiles.iter().find(|p| p.id == s.user).filter(|_| s.profiles.len() > 1) {
            let title = interned(trf("Profil: {0}", &[&crate::users::display_name(whose)]));
            rows.push((row("user", title, Value::Next(String::new()), String::new()), Act::Profiles));
        }
    }
    let sleep = if s.handheld { tr("Ekran zgaśnie. Obudzisz go przyciskiem zasilania.") }
        else { tr("Ekran zgaśnie. Naciśnij Xbox lub PS, żeby wrócić.") };
    rows.push((row("moon", "Uśpij", Value::None, sleep.into()), Act::Sleep));
    let restart = tr("Gry, zapisy i ustawienia zostają na karcie").into();
    rows.push((row("restart", "Uruchom ponownie", Value::None, restart), Act::Ask(Modal::SysRestart)));
    let off = if s.handheld { tr("Włączysz ją przyciskiem zasilania") }
        else { tr("Włączysz ją, odłączając i podłączając zasilanie") }.into();
    rows.push((row("power", "Wyłącz całkowicie", Value::None, off), Act::Ask(Modal::SysOff)));
    rows
}

/// A row's title that has the profile's name in it, for the rest of the run: a row holds its title as
/// a &'static str (ingame::Row), and the names a console is typed are few.
fn interned(text: String) -> &'static str {
    static SEEN: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&have) = seen.iter().find(|&&have| have == text) {
        return have;
    }
    let leaked: &'static str = Box::leak(text.into_boxed_str());
    seen.push(leaked);
    leaked
}

/// Where the groups start: the console's power after what to play and where.
fn groups(rows: &[(Row, Act)]) -> Vec<usize> {
    rows.iter().position(|(_, act)| matches!(act, Act::Sleep)).into_iter().collect()
}

pub fn build(t: &mut Tree, s: &State) {
    let Some(idx) = s.sys_menu else { return };
    t.el("ig sysmenu", css().abs().left(0.0).top(0.0).right(0.0).bottom(0.0), |t| {
        veil(t, s, tr("Menu systemowe"));
        let both = rows(s);
        let groups = groups(&both);
        let rows: Vec<Row> = both.into_iter().map(|(row, _)| row).collect();
        t.el("ig-panel sm-panel", css().abs().left(SAFE_X).top(TOP).w(760.0), |t| {
            // Every row; on a handheld's shorter screen a window of them round the focus.
            let take = if s.handheld { 6 } else { rows.len() };
            let from = idx.saturating_sub(2).min(rows.len().saturating_sub(take));
            menu_list(t, &rows, idx, from..from + take, &groups, css());
        });
        let hints = css().abs().left(SAFE_X).right(SAFE_X).bottom(SAFE_Y).rigid().flex().center().gap(S7).h(H_L);
        t.el("hints hints-abs", hints.fs(T_XS).color(TEXT_2), |t| {
            if let Some(row) = rows.get(idx) {
                menu_hint(t, row);
            }
            hint(t, &[Btn::B, Btn::Guide], "Zamknij");
        });
    });
}

/// Whether the menu is over a game the game host runs, paused for it (as rows() shows it), rather
/// than over the console's own screens: s.host says only that this console has a game host, which
/// its own run always does. On the TrimUI, B in the menu opened from Start resumed a game that was
/// not there and left the screen empty.
fn over_game(s: &State) -> bool {
    s.host && s.playing.is_some()
}

/// The menu takes every button while it is open (sysInput).
pub fn input(s: &mut State, a: Action) -> bool {
    let Some(idx) = s.sys_menu else { return false };
    let mut rows = rows(s);
    match a {
        Action::Up => s.sys_menu = Some(idx.saturating_sub(1)),
        Action::Down => s.sys_menu = Some((idx + 1).min(rows.len() - 1)),
        Action::Back | Action::Guide => {
            s.sys_menu = None;
            if over_game(s) { super::ingame::resume(s); }
        }
        Action::GuideHold => {
            s.sys_menu = None;
            sleep_now(s);
        }
        Action::Accept => {
            s.sys_menu = None;
            match rows.swap_remove(idx.min(rows.len() - 1)).1 {
                Act::Play => home::play_last(s),
                Act::Resume => super::ingame::resume(s),
                Act::Start if over_game(s) => {
                    if let Some(p) = s.playing.clone() { super::ingame::leave(s, &p); }
                }
                Act::Start => go(s, Screen::Home),
                Act::Wifi => network::open_wifi(s, if over_game(s) { Screen::InGame } else { Screen::Home }),
                Act::Party => super::party::open(s),
                Act::Pads if over_game(s) => super::players::open(s),
                Act::Pads => network::back_to_settings(s, "Pady i gracze", 0),
                // Over a game waiting in the host it is left first, as Start leaves it, and the list
                // opens when it has ended (App::played).
                Act::Profiles if over_game(s) => {
                    if let Some(p) = s.playing.clone() {
                        super::ingame::leave(s, &p);
                        s.profiles_next = true;
                    }
                }
                Act::Profiles => {
                    let at = s.profiles.iter().position(|p| p.id == s.user).unwrap_or(0);
                    network::back_to_settings(s, super::settings::PROFILES, at);
                }
                Act::Sleep => sleep_now(s),
                // The safe answer in focus.
                Act::Ask(modal) => {
                    s.modal = Some(modal);
                    s.focus = 1;
                }
            }
        }
        _ => return false,
    }
    true
}
