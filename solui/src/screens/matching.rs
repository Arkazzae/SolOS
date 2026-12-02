//! Matching a game by hand (SCREENS match in makieta.js): which game of the
//! console's tables a file is, when it was not recognised or was taken for
//! another. Its file's name seeds the search; X changes the text on the
//! keyboard and the search runs once it is confirmed, as each one reads a
//! whole console's table. The games found show their year and studio,
//! which tell same-titled ones apart; under them, "not a game of the
//! tables" and, after a choice, back to what the tables find. On the
//! console sold games find, choose and forget do it (net.rs); the mockup's
//! finds its own games (model::match_find).

use crate::input::Action;
use crate::model::{self, Art, Hit, Kb, Match, MatchStep, NetAsk, Screen, State, Tone as Toned, tr, trf};
use crate::screens::common::*;
use crate::screens::keyboard::{self, Out};
use crate::screens::setup::{seeking, setup};
use crate::screens::go;
use crate::ui::*;

/// The rows the list shows at once, around the one in focus.
const ROWS: usize = 6;

const NOT: (&str, &str) = ("To nie gra z bazy", "Tytuł zostaje z nazwy pliku, bez opisu i okładki z bazy");
const AUTO: (&str, &str) = ("Rozpoznawaj automatycznie", "Jak przed ręcznym wyborem");

/// Opens the screen for the game whose page is open (openMatch).
pub fn open(s: &mut State) {
    let Some(g) = s.game else { return };
    let q = model::game(g.sys, g.title).map_or(g.title, |x| x.name).to_owned();
    let chosen = crate::games::known_of(g.sys, g.title).is_some_and(|k| k.chosen);
    let hits = if s.console { Vec::new() } else { model::match_find(g.sys, &q) };
    // The console's own looks the file's name up in its tables first.
    let step = if s.console { MatchStep::Seek } else { MatchStep::List };
    if s.console {
        s.net_asks.push(NetAsk::Find { sys: g.sys.into(), text: q.clone() });
    }
    s.matching = Some(Match { q, step, sel: 0, chosen, hits });
    s.kb = Kb::default();
    go(s, Screen::Match);
}

pub fn build(t: &mut Tree, s: &State) {
    let Some(m) = &s.matching else { return };
    if m.step == MatchStep::Type {
        let body = |t: &mut Tree| {
            t.el("wifi-pass", css().col().center(), |t| {
                t.text("h-l", h_l(), tr("Szukaj gry"));
                keyboard::field(t, &s.kb, &m.q, false);
                keyboard::keys(t, &s.kb, "Szukaj", false);
            });
        };
        setup(t, s, None, body, |t| keyboard::hints(t, "Szukaj"));
        return;
    }
    let subs: Vec<String> = m.hits.iter().map(|h| [h.year.as_str(), h.dev.as_str()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ")).collect();
    let mut all: Vec<(&str, &str, Option<(&str, Tone)>)> = m.hits.iter().zip(&subs).map(|(h, sub)| (h.title.as_str(), sub.as_str(), None)).collect();
    all.push((tr(NOT.0), tr(NOT.1), None));
    if m.chosen {
        all.push((tr(AUTO.0), tr(AUTO.1), None));
    }
    // A window of the list around the row in focus.
    let from = m.sel.saturating_sub(2).min(all.len().saturating_sub(ROWS));
    let shown = &all[from..(from + ROWS).min(all.len())];
    let body = |t: &mut Tree| {
        t.el("wifi-list", css().w(1100.0).ml_auto().mr_auto(), |t| {
            t.text("h-l", h_l(), tr("Która to gra?"));
            t.text("lead", lead(), &trf("Szukam: „{0}”. Wybrana gra da tytuł, rok, studio i okładkę.", &[&m.q]));
            if m.step == MatchStep::Seek {
                seeking(t, s, "Szukam w bazie");
                return;
            }
            if m.hits.is_empty() {
                t.text("lead", lead(), &format!("Nic w bazie nie pasuje do „{}”.", m.q));
            }
            opts(t, css().mt(S7), shown, m.sel - from);
        });
    };
    setup(t, s, None, body, |t| {
        hint(t, &[Btn::A], "Wybierz");
        hint(t, &[Btn::X], "Zmień wyszukiwanie");
        hint(t, &[Btn::B], "Wstecz");
    });
}

pub fn input(s: &mut State, a: Action) -> bool {
    let (Some(m), Some(g)) = (s.matching.as_mut(), s.game) else { return false };
    match m.step {
        MatchStep::Seek => return true,
        MatchStep::Type => {
            match keyboard::input(&mut s.kb, &mut m.q, a, false) {
                Out::Done => search(s, g.sys),
                Out::Back => m.step = MatchStep::List,
                Out::Taken => {}
                Out::Ignored => return false,
            }
            return true;
        }
        MatchStep::List => {}
    }
    let total = m.hits.len() + 1 + usize::from(m.chosen);
    match a {
        Action::Up => m.sel = m.sel.saturating_sub(1),
        Action::Down => m.sel = (m.sel + 1).min(total - 1),
        Action::X => {
            m.step = MatchStep::Type;
            s.kb = Kb::default();
        }
        Action::Back => go(s, Screen::Game),
        Action::Accept => {
            let (hit, sel, hits) = (m.hits.get(m.sel).cloned(), m.sel, m.hits.len());
            choose(s, g.sys, hit, sel == hits);
        }
        _ => return false,
    }
    true
}

/// The text confirmed: the tables looked up, on the console; the mockup's
/// own games after a moment, as its search takes one.
fn search(s: &mut State, sys: &'static str) {
    let Some(m) = s.matching.as_mut() else { return };
    (m.step, m.sel) = (MatchStep::Seek, 0);
    if s.console {
        let text = m.q.clone();
        s.net_asks.push(NetAsk::Find { sys: sys.into(), text });
    } else {
        s.later.push((0.6, model::Later::Found));
    }
}

/// A game picked, none (not a game of the tables), or back to what the
/// tables find; on the console sold keeps it and the card is read again.
fn choose(s: &mut State, sys: &'static str, hit: Option<Hit>, none: bool) {
    let stem = s.game.and_then(|g| model::game(g.sys, g.title)).map(|g| g.name.to_owned()).unwrap_or_default();
    let name = match (&hit, none) {
        (Some(h), _) => Some(h.name.clone()),
        (None, true) => Some("-".to_owned()),
        (None, false) => None,
    };
    if s.console {
        s.net_asks.push(NetAsk::Choose { sys: sys.into(), stem, name });
    }
    s.matching = None;
    go(s, Screen::Game);
    match (hit, none) {
        (Some(h), _) => {
            let (title, sub) = (trf("Dopasowano: {0}", &[&h.title]), tr("Okładkę pobierzesz w Ustawienia › Gry"));
            s.toast(Art::Icon("check"), &title, sub, Toned::Plain)
        }
        (None, true) => s.toast(Art::Icon("info"), tr("Gra spoza bazy"), tr("Tytuł zostaje z nazwy pliku"), Toned::Plain),
        (None, false) => {
            s.toast(Art::Icon("restart"), tr("Rozpoznawanie automatyczne"), tr("Konsola znów sama rozpozna grę"), Toned::Plain)
        }
    }
}

/// What the tables found (or the mockup's search), on the screen that asked.
pub fn found(s: &mut State, result: Result<Vec<Hit>, String>) {
    let Some(m) = s.matching.as_mut().filter(|m| m.step == MatchStep::Seek) else { return };
    m.step = MatchStep::List;
    match result {
        Ok(hits) => m.hits = hits,
        Err(why) => {
            eprintln!("solui: sold games find: {why}");
            s.toast(Art::Icon("warn"), "Nie przeszukano bazy", &why, Toned::Danger);
        }
    }
}
