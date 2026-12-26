//! The players: which pad is which player (Pady i gracze, the game's
//! menu), the pads coming and going said in notifications, and Ustaw
//! graczy (Modal::Players), where each pad in turn presses A and takes the
//! next number. Input seats the pads (crate::input); the frame loop gives
//! the state their seats (App::pads_now, seats_now here) and the pad of each
//! press (State::pressed_by), and takes the seating chosen (State::reseat)
//! to Input and, from the game's menu, to the game host.

use crate::input::{Action, PLAYERS};
use crate::model::{Art, Modal, Seat, State, plural, tr, trf};
use crate::model::Tone as Notice;
use crate::screens::common::*;
use crate::ui::*;

/// The schematics of the two PlayStation controller layouts.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Layout {
    Ps4,
    Ps5,
}

pub(super) fn layout(label: &str) -> Option<Layout> {
    match label {
        "DualShock 4" => Some(Layout::Ps4),
        "DualSense" | "DualSense Edge" => Some(Layout::Ps5),
        _ => None,
    }
}

/// Match the controller just paired on its confirmation screen. Elsewhere,
/// follow the last pad used and fall back to the first seat on hotplug.
pub(super) fn current(s: &State) -> Option<Layout> {
    if s.handheld {
        return None;
    }
    let mut pads = s.seats.iter().flatten();
    let selected = if s.screen == crate::model::Screen::PairDone { &s.paired_pad } else { &s.pressed_by };
    let active = selected.as_ref().and_then(|id| pads.clone().find(|p| &p.id == id));
    layout(&active.or_else(|| pads.next())?.label)
}

pub(super) fn playstation(s: &State) -> bool {
    current(s).is_some()
}

/// "Pad Xbox" for an Xbox pad, else what the kernel calls it.
pub fn pad_name(label: &str) -> String {
    let lower = label.to_lowercase();
    if lower.contains("xbox") || lower.contains("x-box") || label.is_empty() {
        tr("Pad Xbox").to_owned()
    } else {
        label.to_owned()
    }
}

/// A pad's charge, by id, when it tells it.
fn charge_of(s: &State, id: &str) -> Option<u8> {
    s.charges.iter().find(|(pad, _)| pad == id).map(|&(_, b)| b)
}

/// A player's charge (0: the first), the mockup's pad's its own.
pub fn charge(s: &State, player: usize) -> Option<u8> {
    let seat = s.seats.get(player)?.as_ref()?;
    if seat.id == crate::input::BUILTIN {
        return None;
    }
    if s.console { charge_of(s, &seat.id) } else { s.battery }
}

/// A player's row in Pady i gracze: "Pad Xbox · bateria 80 %", or "Brak
/// pada".
pub fn row(s: &State, player: usize) -> String {
    match &s.seats[player] {
        _ if player == 0 && !s.pad_on => tr("Brak pada").into(),
        None => tr("Brak pada").into(),
        // A handheld's own pad, which tells no charge of its own (the status has the handheld's).
        Some(seat) if seat.id == crate::input::BUILTIN => tr("Wbudowane przyciski").into(),
        Some(seat) => match charge(s, player) {
            Some(b) => format!("{} · {}", pad_name(&seat.label), trf("bateria {0} %", &[&b.to_string()])),
            None => pad_name(&seat.label),
        },
    }
}

/// Whether the row is drawn in the accent: no pad, or one running low.
pub fn warn(s: &State, player: usize) -> bool {
    s.seats[player].is_none() || (player == 0 && !s.pad_on) || charge(s, player).is_some_and(|b| b <= 15)
}

/// "Gracz 2", with its charge when the pad tells it.
pub fn who(s: &State, player: usize) -> String {
    match charge(s, player) {
        Some(b) => trf("Gracz {0} · bateria {1} %", &[&(player + 1).to_string(), &b.to_string()]),
        None => trf("Gracz {0}", &[&(player + 1).to_string()]),
    }
}

/// Whether a row of Pady i gracze shows: a player's beyond the first while
/// a pad sits there, Ustaw graczy while there are two pads to seat.
pub fn shown(s: &State, id: &str) -> bool {
    match id {
        "pad.player-2" => s.seats[1].is_some(),
        "pad.player-3" => s.seats[2].is_some(),
        "pad.player-4" => s.seats[3].is_some(),
        "pad.seat" => s.pads > 1,
        // A handheld's own buttons are the same in either (the game host's game_buttons): only a
        // Bluetooth pad's change, so the row shows while one is here.
        "pad.buttons" if s.handheld => s.seats.iter().flatten().any(|seat| seat.id != crate::input::BUILTIN),
        _ => true,
    }
}

/// The pads' seats as Input has them now; true when they changed. With
/// `say`, a pad that comes while another plays is said with its number,
/// and one that goes while another stays with the number it had.
pub fn seats_now(s: &mut State, seats: [Option<crate::input::Seat>; PLAYERS], say: bool) -> bool {
    let same = |a: &Option<Seat>, b: &Option<crate::input::Seat>| match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.id == b.id && a.label == b.label,
        _ => false,
    };
    if s.seats.iter().zip(&seats).all(|(a, b)| same(a, b)) {
        return false;
    }
    let was = std::mem::replace(&mut s.seats, seats.map(|x| x.map(|x| Seat { id: x.id.into(), label: x.label.into() })));
    let ids = |seats: &[Option<Seat>; PLAYERS]| seats.iter().flatten().map(|x| x.id.clone()).collect::<Vec<_>>();
    let (before, now) = (ids(&was), ids(&s.seats));
    if say && !matches!(s.modal, Some(Modal::Party(_))) && !before.is_empty() && !now.is_empty() {
        let came: Vec<usize> = (0..PLAYERS).filter(|&p| s.seats[p].as_ref().is_some_and(|x| !before.contains(&x.id))).collect();
        for p in came {
            let sub = who(s, p);
            s.toast(Art::Icon("pad"), tr("Pad połączony"), &sub, Notice::Plain);
        }
        for (p, _) in was.iter().enumerate().filter(|(_, x)| x.as_ref().is_some_and(|x| !now.contains(&x.id))) {
            let sub = trf("To był Gracz {0}", &[&(p + 1).to_string()]);
            s.toast(Art::Icon("padOff"), tr("Pad rozłączony"), &sub, Notice::Plain);
        }
    }
    // Ustaw graczy: a pad gone has no seat to take.
    s.seating.retain(|id| now.contains(id));
    done(s);
    super::settings::refocus(s);
    true
}

/// Opens Ustaw graczy.
pub fn open(s: &mut State) {
    s.seating.clear();
    s.modal = Some(Modal::Players);
}

/// Take the next number once per connected controller.
pub(super) fn claim(s: &mut State) -> bool {
    let Some(id) = &s.pressed_by else { return false };
    if s.seating.contains(id) || !s.seats.iter().flatten().any(|x| x.id == *id) {
        return false;
    }
    s.seating.push(id.clone());
    s.buzz.push(id.clone());
    true
}

/// Its buttons: A on a pad gives it the next number (and a buzz); once
/// every pad has one, they are the players. B, or the Xbox button, leaves
/// them as they were.
pub fn input(s: &mut State, a: Action) -> bool {
    match a {
        Action::Accept => {
            if claim(s) {
                done(s);
            }
        }
        Action::Back | Action::Guide => s.modal = None,
        _ => {}
    }
    true
}

/// Every pad has its number: the seating goes to Input, and the modal
/// closes.
fn done(s: &mut State) {
    let pads = s.seats.iter().flatten().count();
    if s.modal != Some(Modal::Players) || s.seating.is_empty() || s.seating.len() < pads {
        return;
    }
    s.modal = None;
    let order = std::mem::take(&mut s.seating);
    // The mockup has no pads to seat: the order is its seats' own.
    if !s.console {
        return;
    }
    s.reseat = Some(order);
    let sub = trf("{0} w nowej kolejności", &[&plural(pads, "pad", "pady", "padów")]);
    s.toast(Art::Icon("pad"), tr("Gracze ustawieni"), &sub, Notice::Plain);
}

/// The game's menu's row: Ustaw graczy, while two pads play.
pub fn menu_row(s: &State) -> crate::screens::ingame::Row {
    let off = s.pads < 2;
    let help = if off { tr("Potrzeba co najmniej dwóch padów") } else { tr("Każdy po kolei naciska A lub krzyżyk") };
    let value = crate::screens::ingame::Value::Next(String::new());
    crate::screens::ingame::Row { icon: "padLine", title: tr("Ustaw graczy"), value, help: help.to_owned(), off }
}

/// The modal: the numbers taken so far, and whose turn it is.
pub fn modal(t: &mut Tree, s: &State) {
    let frame = css().abs().left_pct(0.5).top_pct(0.5).translate_own(-0.5, -0.5).w(1040.0).grid();
    let cols = vec![taffy::prelude::length(128.0), taffy::prelude::fr(1.0)];
    let pads = s.seats.iter().flatten().count().max(1);
    t.el("modal", frame.cols(cols).gap(S7).items(AlignItems::START).pad(S8, S8).r(R_PANEL).bg(SURFACE), |t| {
        ic(t, "pad", Tone::None, true, css());
        t.el("", css(), |t| {
            t.text("h-m", h_m(), tr("Ustaw graczy"));
            let next = (s.seating.len() + 1).min(pads).to_string();
            let lead_text = trf("Gracz {0} naciska A lub krzyżyk na swoim padzie.", &[&next]);
            t.text("lead", lead().mt(S3), &lead_text);
            let rows: Vec<(String, String)> = (0..pads)
                .map(|p| {
                    let title = trf("Gracz {0}", &[&(p + 1).to_string()]);
                    let label = s.seating.get(p).and_then(|id| s.seats.iter().flatten().find(|x| &x.id == id));
                    (title, label.map_or_else(|| tr("Czeka na gracza").to_owned(), |x| pad_name(&x.label)))
                })
                .collect();
            let icon = |p: usize| Some((if p < s.seating.len() { "check" } else { "pad" }, Tone::None));
            let rows: Vec<_> = rows.iter().enumerate().map(|(p, (title, sub))| (title.as_str(), sub.as_str(), icon(p))).collect();
            opts_on(t, css().mt(S6), &rows, s.seating.len(), BG);
            let hints = css().rigid().flex().center().gap(S7).h(H_L).mt(S5).fs(T_XS).color(TEXT_2);
            t.el("hints modal-hints", hints, |t| {
                hint(t, &[Btn::A], "Zajmij numer");
                hint(t, &[Btn::B], "Zostaw jak było");
            });
        });
    });
}

/// The number of the pad paired last, for its first screen: where it sits,
/// or, not connected yet, after the pads that play (it comes last).
pub fn paired_player(s: &State) -> usize {
    let at = s.paired_pad.as_ref().and_then(|id| s.seats.iter().position(|x| x.as_ref().is_some_and(|x| &x.id == id)));
    match at {
        Some(p) => p + 1,
        None if s.console && s.pair_settings => (s.seats.iter().flatten().count() + 1).min(PLAYERS),
        None => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Seat as Pad;
    use crate::model::Screen;

    const X: &str = "Xbox Wireless Controller";

    /// The console's own state with these pads seated, said as at the start.
    fn console(ids: &[&'static str]) -> State {
        let mut s = State::daily();
        (s.console, s.seats, s.pads) = (true, Default::default(), ids.len());
        seats_now(&mut s, seats(ids), false);
        s
    }

    fn seats(ids: &[&'static str]) -> [Option<Pad<'static>>; PLAYERS] {
        std::array::from_fn(|p| ids.get(p).map(|&id| Pad { id, label: X }))
    }

    #[test]
    fn confirmation_shows_the_new_pad_then_returns_to_the_active_pad() {
        let mut s = console(&["aa", "bb", "cc"]);
        s.seats[1].as_mut().unwrap().label = "DualShock 4".into();
        s.seats[2].as_mut().unwrap().label = "DualSense Edge".into();
        s.screen = Screen::PairDone;
        s.paired_pad = Some("bb".into());
        s.pressed_by = Some("cc".into());
        assert_eq!(current(&s), Some(Layout::Ps4));
        s.screen = Screen::Home;
        assert_eq!(current(&s), Some(Layout::Ps5));
        s.pressed_by = Some("aa".into());
        assert_eq!(current(&s), None);
    }

    /// Every notification, the one shown first.
    fn said(s: &State) -> Vec<(String, String)> {
        s.toast.iter().chain(&s.toasts).map(|t| (t.title.clone(), t.sub.clone())).collect()
    }

    /// Pady i gracze shows a row for each player with a pad, and Ustaw
    /// graczy once there are two.
    #[test]
    fn a_row_a_player() {
        let mut s = console(&["aa"]);
        assert!(!shown(&s, "pad.player-2") && !shown(&s, "pad.seat") && shown(&s, "pad.player-1"));
        (s.pads, s.charges) = (2, vec![("bb".into(), 12)]);
        seats_now(&mut s, seats(&["aa", "bb"]), false);
        assert!(shown(&s, "pad.player-2") && shown(&s, "pad.seat") && !shown(&s, "pad.player-3"));
        assert_eq!((row(&s, 0), row(&s, 1)), ("Pad Xbox".to_owned(), "Pad Xbox · bateria 12 %".to_owned()));
        assert!(!warn(&s, 0) && warn(&s, 1));
    }

    /// A pad come while another plays is said with its number, one gone
    /// with the number it had; at the start neither.
    #[test]
    fn pads_come_and_go_with_their_numbers() {
        let mut s = console(&["aa"]);
        assert!(said(&s).is_empty());
        assert!(seats_now(&mut s, seats(&["aa", "bb"]), true));
        assert!(!seats_now(&mut s, seats(&["aa", "bb"]), true));
        seats_now(&mut s, seats(&["bb"]), true);
        let pl = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(said(&s), [pl("Pad połączony", "Gracz 2"), pl("Pad rozłączony", "To był Gracz 1")]);
    }

    /// Ustaw graczy: A on each pad in turn gives it the next number, with a
    /// buzz; a second press, or the remote's, takes none; the last one sets
    /// them. B leaves them as they were.
    #[test]
    fn each_pad_takes_its_number() {
        let mut s = console(&["aa", "bb"]);
        open(&mut s);
        let press = |s: &mut State, by: Option<&str>| {
            s.pressed_by = by.map(String::from);
            input(s, Action::Accept);
        };
        press(&mut s, Some("bb"));
        press(&mut s, Some("bb"));
        press(&mut s, None);
        assert_eq!((s.modal, s.seating.clone(), s.buzz.clone()), (Some(Modal::Players), vec!["bb".into()], vec!["bb".into()]));
        press(&mut s, Some("aa"));
        assert_eq!((s.modal, s.reseat.clone()), (None, Some(vec!["bb".to_owned(), "aa".to_owned()])));
        assert_eq!(said(&s), [("Gracze ustawieni".to_owned(), "2 pady w nowej kolejności".to_owned())]);
        let mut s = console(&["aa", "bb"]);
        open(&mut s);
        press(&mut s, Some("bb"));
        input(&mut s, Action::Back);
        assert_eq!((s.modal, s.reseat.clone()), (None, None));
        // A pad gone while the rest press: the ones left are enough.
        let mut s = console(&["aa", "bb", "cc"]);
        open(&mut s);
        press(&mut s, Some("cc"));
        press(&mut s, Some("aa"));
        seats_now(&mut s, seats(&["aa", "cc"]), true);
        assert_eq!(s.reseat, Some(vec!["cc".to_owned(), "aa".to_owned()]));
    }

    /// A pad running low says which player it is, once.
    #[test]
    fn a_low_pad_says_its_player() {
        let mut s = console(&["aa", "bb"]);
        crate::screens::charge(&mut s, vec![("aa".into(), 80), ("bb".into(), 14)]);
        crate::screens::charge(&mut s, vec![("aa".into(), 80), ("bb".into(), 13)]);
        assert_eq!(said(&s), [("Słaba bateria pada".to_owned(), "Gracz 2 · 14 %. Podłącz kabel.".to_owned())]);
        assert_eq!(s.battery, Some(13));
    }

    /// A pad paired from Settings beside one that plays is Player 2.
    #[test]
    fn the_paired_pads_number() {
        let mut s = console(&["aa"]);
        s.pair_settings = true;
        s.paired_pad = Some("bb".into());
        assert_eq!(paired_player(&s), 2);
        seats_now(&mut s, seats(&["bb", "aa"]), false);
        assert_eq!(paired_player(&s), 1);
        assert_eq!(paired_player(&State::daily()), 1);
    }

    /// The focus on a row that goes from view, as its pad goes, moves to
    /// the row before that shows.
    #[test]
    fn focus_leaves_a_row_gone() {
        let mut s = console(&["aa", "bb"]);
        s.set_idx = crate::model::SETTINGS.iter().position(|c| c.name == "Pady i gracze").unwrap();
        let opts = crate::model::SETTINGS[s.set_idx].opts;
        let seat = opts.iter().position(|o| o.id == "pad.seat").unwrap();
        (s.screen, s.in_page, s.set_opt) = (Screen::Settings, true, seat);
        s.pads = 1;
        seats_now(&mut s, seats(&["aa"]), true);
        assert_eq!(opts[s.set_opt].id, "pad.player-1");
    }

    /// Drawn with a number taken (its row's check, an icon baked at that
    /// size), over Settings and over the game's menu.
    #[test]
    fn drawn() {
        let mut s = console(&["aa", "bb"]);
        open(&mut s);
        s.seating.push("bb".into());
        for screen in [Screen::Settings, Screen::InGame] {
            s.screen = screen;
            s.playing = Some(crate::model::Playing { sys: "nes", title: "Test", seed: 0, at: "1 min".into(), frame: None, dir: None });
            super::super::build(&mut Tree::new(), &s);
        }
    }

    /// The game's menu seats them too, while two pads play.
    #[test]
    fn from_the_games_menu() {
        let s = console(&["aa"]);
        assert!(menu_row(&s).off);
        let mut s = console(&["aa", "bb"]);
        assert!(!menu_row(&s).off);
        s.playing = Some(crate::model::Playing {
            sys: "nes",
            title: "Test",
            seed: 0,
            at: "1 min".into(),
            frame: None,
            dir: None,
        });
        crate::screens::go(&mut s, Screen::InGame);
        s.ig.idx = crate::screens::ingame::ROW_PLAYERS;
        crate::screens::input(&mut s, Action::Accept);
        assert_eq!(s.modal, Some(Modal::Players));
    }
}
