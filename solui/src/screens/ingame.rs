//! A game and its menu under the Xbox button (play and ingame in
//! makieta.js). The game is the game host's on the console; the mockup, and
//! this port where there is no host, shows its frame standing still. The
//! menu goes over that frame: back to the game, a new state saved, a state
//! loaded, the game started over, its picture, its speed (Przyspieszenie) and
//! the performance counter over it, the players seated anew (Ustaw graczy,
//! screens::players), or left with Quick Resume. On the console
//! the host opens the menu (App::menu) with the game's frame and saves, and
//! what is picked goes back to it (State::host_cmds). While the game runs, its
//! corner shows the speed when it is fast and the counter when it is on
//! (corner): the host draws it over the game, the mockup on its still frame.

use crate::batch::Rgba;
use crate::input::Action;
use crate::model::{self, Art, FEATURED_STATES, HostCmd, Ig, Launch, Modal, OLDER_ROWS, Playing, Save, SaveKind, Screen, State, plural, tr, trf};
use crate::model::Tone as Notice;
use crate::screens::common::*;
use crate::screens::go;
use crate::ui::*;

/// The game starts (when there is no game host): its screen, with how long
/// it has been played, as its Quick Resume or Start knows it.
pub fn play(s: &mut State, l: Launch) {
    let qr = s.saves(l.sys, l.title).into_iter().find(|x| x.kind == SaveKind::Qr).map(|x| x.at);
    let rec = model::recent().iter().find(|r| r.sys == l.sys && r.title == l.title).map(|r| r.play.to_owned());
    let at = qr.or(rec).unwrap_or_else(|| "1 min".to_owned());
    s.playing = Some(Playing { sys: l.sys, title: l.title, seed: l.seed, at, frame: None, dir: None });
    s.speed = 0;
    go(s, Screen::Play);
}

/// What opening the game's screen does (its enter()): once, a word that the
/// menu is under the Xbox button.
pub fn enter(s: &mut State) {
    // On the console the game host has the display: there is nothing to say it on.
    if !s.play_hinted && !s.host {
        s.play_hinted = true;
        let sub = if s.playing.as_ref().is_some_and(|p| !model::supports_states(p.sys)) {
            tr("Przed wyjściem zapisz grę w jej menu.")
        } else {
            tr("Zapis i wczytanie stanu, wyjście z gry")
        };
        let title = if s.handheld { tr("Menu gry pod przyciskiem Menu") }
            else if super::players::playstation(s) { tr("Menu gry pod przyciskiem PS") } else { tr("Menu gry pod przyciskiem Xbox") };
        s.toast(Art::Icon("menu"), title, sub, Notice::Plain);
    }
}

/// The game's frame near as the host shows it (Skalowanie, Proporcje, Tło): as
/// many whole times as fit (or as chosen, or the whole height), as wide as
/// that, or stretched to the screen's shape (a panorama straight), on black
/// or on itself covering the screen, shrunk to a few pixels and so blurred, dimmed.
fn frame(t: &mut Tree, s: &State, p: &Playing) {
    let sys = model::system_by_id(p.sys);
    let game = model::game(p.sys, p.title);
    let ((w, h), path) = match (&p.frame, game.filter(|g| g.snap.is_some())) {
        (Some((path, size)), _) => (*size, path.clone()),
        (None, Some(g)) => (g.snap.unwrap_or(sys.res), format!("snap/{}.webp", g.img)),
        (None, None) => (sys.res, format!("shots/{}-{}.webp", p.sys, p.seed)),
    };
    let (vw, vh) = crate::ui::view();
    let ((w, h), (size, aspect, background)) = ((f32::from(w), f32::from(h)), s.picture());
    let wide = matches!(aspect, "stretch" | "panorama");
    let across = if wide { (w / h).max(vw / vh) } else { w / h };
    let fits = (vh / h).min(vw / (h * across));
    let whole = if fits < 1.0 { fits } else { fits.floor() };
    let k = match size.strip_suffix('x').and_then(|n| n.parse::<f32>().ok()) {
        Some(n) => whole.min(n),
        None if size == "whole" => whole,
        None => fits,
    };
    // Positioned boxes paint over those in flow: the blurred game and its dimming go before the frame's box.
    let blur = background == "blur";
    if blur {
        let blurred = Picture { path: path.clone(), fit: Fit::Blur, shrink: Some((480, 270)) };
        t.el("play-blur", css().fill().bg(BLACK), |t| t.picture("", css().fill(), blurred));
        t.leaf("play-dim", css().fill().bg(BLACK.alpha(0.58)));
    }
    t.el("play", css().fill().grid().place_center().bg(if blur { BLACK.alpha(0.0) } else { BLACK }), |t| {
        let size = ((h * k * across).round(), (h * k).round());
        t.picture("play-frame", css().size(size.0, size.1), Picture { path, fit: Fit::Fill, shrink: None });
    });
}

/// The game itself (play), with its corner: on the console the host draws the corner over the
/// game with what it measures; here, standing still, the mockup's numbers (PERF_LINES).
pub fn play_screen(t: &mut Tree, s: &State) {
    if let Some(p) = &s.playing {
        frame(t, s, p);
        let perf = perf_on(s).then(|| PERF_LINES[s.speed.min(PERF_LINES.len() - 1)].to_owned());
        corner(t, &Corner { fast: fast(s.speed), perf, saved: None, unlocked: None });
    }
}

/// What the corners of a running game show: Przyspieszenie's badge (SPEEDS) while the game runs
/// fast, Licznik wydajności's line while it is on, for a moment a quick save's note ("Stan 3
/// zapisany", quick_saved), and across from them an achievement unlocked, as a notification.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Corner {
    pub fast: Option<&'static str>,
    pub perf: Option<String>,
    pub saved: Option<String>,
    /// An achievement unlocked: the notification's two lines.
    pub unlocked: Option<(String, String)>,
}

impl Corner {
    pub fn is_empty(&self) -> bool {
        self.fast.is_none() && self.perf.is_none() && self.saved.is_none() && self.unlocked.is_none()
    }
}

/// How long a quick save's note stays in the game's corner (the game host's).
pub const SAVED_FOR: std::time::Duration = std::time::Duration::from_secs(2);

/// How long an achievement's notification stays over the game (the game host's).
pub const UNLOCKED_FOR: std::time::Duration = std::time::Duration::from_secs(5);

/// The note a quick save leaves in the game's corner: the state's number.
pub fn quick_saved(n: u32) -> String {
    trf("Stan {0} zapisany", &[&n.to_string()])
}

/// The badge of a speed, an index in SPEEDS; none at the game's own.
pub fn fast(speed: usize) -> Option<&'static str> {
    model::SPEEDS.get(speed).map(|&(_, badge)| badge).filter(|badge| !badge.is_empty())
}

/// The counter as the mockup has it, standing still, by the speed: a frame of 3,2 ms, so four fit
/// in a refresh, and no limit runs as many.
const PERF_LINES: [&str; 4] = ["60 fps · 100 % · 3,2 ms", "60 fps · 200 % · 3,2 ms", "60 fps · 400 % · 3,2 ms", "60 fps · 400 % · 3,2 ms"];

/// Licznik wydajności (Obraz, and the game's menu).
fn perf_on(s: &State) -> bool {
    s.setting("video.perf") == Some(1)
}

/// The running game's corner (play-corner in makieta.js): top left, where no notification goes.
pub fn corner(t: &mut Tree, c: &Corner) {
    if c.is_empty() {
        return;
    }
    t.el("play-corner", css().abs().left(SAFE_X).top(SAFE_Y).flex().center().gap(S3), |t| {
        if let Some(badge) = c.fast {
            pill(t, tr(badge), Tone::Accent, Some("bolt"), false, "play-fast");
        }
        if let Some(line) = &c.perf {
            t.el("pill play-perf", pill_css(false, false).tnum(), |t| t.anon(line));
        }
        if let Some(note) = &c.saved {
            pill(t, note, Tone::None, Some("save"), false, "play-saved");
        }
    });
    // Where the screens' notifications are, in their capsule (screens::toasts).
    if let Some((title, sub)) = &c.unlocked {
        t.el("toasts", css().abs().right(SAFE_X).top(SAFE_Y).z(2), |t| {
            let capsule = css().flex().center().gap(S4).max_w(640.0).min_h(96.0).pad4(S4, S6, S4, S4).r(48.0);
            t.el("toast in", capsule.bg(Rgba::hex(0x1d1d21)), |t| {
                t.icon("", css().ml(S3).color(ACCENT), "trophy", I_L);
                t.el("", css().shrinks(), |t| {
                    t.text("", css().ellipsis().fs(T_S).fw(600.0).lh(1.2), title);
                    t.text("", css().ellipsis().fs(T_XS).color(TEXT_2), sub);
                });
            });
        });
    }
}

/// "1 stan", "2 stany", "5 stanów".
fn stany(n: usize) -> String {
    plural(n, "stan", "stany", "stanów")
}

/// The game's states, the newest first.
fn states(s: &State, p: &Playing) -> Vec<Save> {
    let saves = s.saves(p.sys, p.title).into_iter();
    let mut list: Vec<Save> = saves.filter(|x| matches!(x.kind, SaveKind::State(_))).collect();
    list.sort_by_key(|x| std::cmp::Reverse(number(x)));
    list
}

fn number(save: &Save) -> u32 {
    if let SaveKind::State(n) = save.kind { n } else { 0 }
}

/// Hardcore RetroAchievements, in a game with a set: no states.
pub(crate) fn hard(s: &State) -> bool {
    s.ra_hardcore() && !s.ra_no_set
}

/// A row of the menu: its icon, what it does, what it shows at its right, the line said under the
/// list while it has focus, and whether it can now.
pub(crate) struct Row {
    pub icon: &'static str,
    pub title: &'static str,
    pub value: Value,
    pub help: String,
    pub off: bool,
}

/// What a row shows at its right, as a setting's row does: nothing, a value, a choice (◂ ▸ around
/// it in focus), a switch, or a chevron to what it opens, after a value if there is one.
#[derive(PartialEq)]
pub(crate) enum Value {
    None,
    Text(String),
    Choice(String),
    Switch(bool),
    Next(String),
}

/// A line "Name · what it does" (SHADER_LINES, SPEED_LINES) as a choice's value and its help.
fn split_line(line: &str) -> (String, String) {
    let (value, help) = line.split_once(" · ").unwrap_or((line, ""));
    let mut chars = help.chars();
    let help = chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect());
    (value.to_owned(), help)
}

/// Where Wygląd obrazu, Przyspieszenie, Licznik wydajności, Ustaw graczy and Uśpij are among the
/// menu's rows. Skalowanie, Proporcje and Tło stay in Settings › Obraz.
pub(crate) const ROW_SHADER: usize = 4;
pub(crate) const ROW_SPEED: usize = 5;
pub(crate) const ROW_PERF: usize = 6;
pub(crate) const ROW_PLAYERS: usize = 7;
/// A multi-disc game inserts its disc picker just before sleep.
pub(crate) const ROW_DISC: usize = 8;
pub(crate) const ROW_SLEEP: usize = 8;

/// Where the menu's groups start, a gap before each: the game (back, states, over), its picture and
/// speed, then the players, sleep and leaving.
const GROUPS: [usize; 2] = [ROW_SHADER, ROW_PLAYERS];

/// The menu's rows (igRows), with Wygląd obrazu, Przyspieszenie, Licznik wydajności, Ustaw graczy
/// and Uśpij before leaving.
fn rows(s: &State, p: &Playing) -> Vec<Row> {
    let states = states(s, p);
    let supported = model::supports_states(p.sys);
    let off = !supported || hard(s);
    let next = states.first().map_or(0, number) + 1;
    let off_line = || tr(match p.sys {
        "psp" => "PSP nie obsługuje stanów gry.",
        _ => "Wyłączone w trybie hardcore",
    }).to_owned();
    let exit_help = if !supported {
        tr("Przed wyjściem zapisz grę w jej menu.")
    } else if off {
        tr("Bez Quick Resume w trybie hardcore")
    } else {
        tr("Quick Resume zapisze, gdzie jesteś")
    };
    let (load, load_help) = match states.first() {
        _ if off => (Value::None, off_line()),
        Some(last) => (Value::Next(stany(states.len())), trf("Ostatni przy {0} gry", &[&last.at])),
        None => (Value::None, tr("Brak zapisanych stanów").to_owned()),
    };
    let shader = s.setting("video.shader").unwrap_or(0).min(model::SHADER_LINES.len() - 1);
    let (shader, shader_help) = split_line(tr(model::SHADER_LINES[shader]));
    // As fast as the console runs it; at its own speed again with each start. Off, it says how to
    // run fast only while held.
    let (speed, speed_help) = split_line(tr(match s.speed {
        0 if s.handheld => model::SPEED_HELD_HANDHELD,
        0 if super::players::playstation(s) => "Wyłączone · Przytrzymaj PS + R1, żeby przyspieszyć",
        n => model::SPEED_LINES[n.min(model::SPEED_LINES.len() - 1)],
    }));
    let row = |icon, title, value, help: &str| Row { icon, title: tr(title), value, help: help.to_owned(), off: false };
    let mut rows = vec![
        row("play", "Wróć do gry", Value::None, tr("Gra stoi, póki menu jest otwarte")),
        // The chord that saves one in the game, without the menu, said where it is to be seen.
        Row {
            off,
            ..row("save", "Zapisz stan", Value::None, &match () {
                _ if off => off_line(),
                _ if s.handheld => trf("Stan {0} · w grze bez menu: Menu + L1", &[&next.to_string()]),
                _ if super::players::playstation(s) => trf("Stan {0} · skrót w grze PS + L1", &[&next.to_string()]),
                _ => trf("Stan {0} · w grze bez menu: Xbox + LB", &[&next.to_string()]),
            })
        },
        Row { off: off || states.is_empty(), ..row("history", "Wczytaj stan", load, &load_help) },
        row("restart", "Zacznij od nowa", Value::None, tr("Od ekranu tytułowego; zapis z gry zostaje")),
        row("frame", "Wygląd obrazu", Value::Choice(shader), &shader_help),
        row("bolt", "Przyspieszenie", Value::Choice(speed), &speed_help),
        row("later", "Licznik wydajności", Value::Switch(perf_on(s)), tr("W rogu gry: klatki na sekundę, prędkość i czas klatki")),
        crate::screens::players::menu_row(s),
        // Holding the Xbox button does the same; here it is to be seen.
        row("moon", "Uśpij", Value::None, if s.handheld { tr("Gra czeka w tym miejscu. Obudzisz ją przyciskiem zasilania.") }
            else { tr("Gra czeka. Obudzisz konsolę przyciskiem Xbox lub PS.") }),
        row("close", "Wyjdź z gry", Value::None, exit_help),
    ];
    if let Some((current, count)) = s.ig.discs {
        let selected = if s.ig.idx == ROW_DISC { s.ig.selected_disc } else { current };
        let help = trf("W napędzie jest płyta {0}. Wybierz płytę i naciśnij A.", &[&current.to_string()]);
        rows.insert(ROW_DISC, row("drive", "Zmień płytę", Value::Choice(format!("{selected} / {count}")), &help));
    }
    rows
}

/// The menu over the game's still frame (ingameHtml).
pub fn build(t: &mut Tree, s: &State) {
    let Some(p) = &s.playing else {
        return;
    };
    let ig = s.ig;
    let sys = model::system_by_id(p.sys);
    let rows = rows(s, p);
    t.el("ig", css().abs().left(0.0).top(0.0).right(0.0).bottom(0.0), |t| {
        frame(t, s, p);
        veil(t, s, tr("W grze"));
        t.el("ig-panel", css().abs().left(SAFE_X).top(TOP).w(760.0), |t| {
            t.text("eyebrow", css().fs(T_XS).fw(700.0).color(TEXT_2), &format!("{} · Grano {}", sys.short, p.at));
            t.text("h-l ig-title", h_l().mt(S3), p.title);
            if ig.load {
                // The newest states, and Starsze stany for the rest; or the rest, a window of them.
                let all = states(s, p);
                let sub = if ig.older { tr("Starsze stany. Gra wróci do chwili zapisu stanu.") } else { tr("Gra wróci do chwili zapisu stanu.") };
                t.text("ig-sub", css().mt(S6).fs(T_XS).color(TEXT_2), sub);
                t.el("ig-states", css().mt(S4), |t| {
                    let row = |t: &mut Tree, i: usize, save: &Save, first: usize| {
                        let divider = i > first && i != ig.li + 1;
                        crate::screens::game::save_row(t, s, (p.sys, p.title), save, i == ig.li, false, true, divider);
                    };
                    if ig.older {
                        let older = &all[FEATURED_STATES.min(all.len())..];
                        let take = if s.handheld { 3 } else { OLDER_ROWS };
                        let from = ig.li.saturating_sub(2).min(older.len().saturating_sub(take));
                        for (i, save) in older.iter().enumerate().skip(from).take(take) {
                            row(t, i, save, from);
                        }
                    } else {
                        for (i, save) in all.iter().enumerate().take(FEATURED_STATES) {
                            row(t, i, save, 0);
                        }
                        if let Some(oldest) = all.last().filter(|_| all.len() > FEATURED_STATES) {
                            let n = all.len() - FEATURED_STATES;
                            let line = trf("{0} · najstarszy przy {1} gry", &[&stany(n), &oldest.at]);
                            older_row(t, &line, ig.li == FEATURED_STATES, ig.li + 1 != FEATURED_STATES);
                        }
                    }
                });
            } else {
                // The disc row can take the list past what fits on the TV too.
                let take = if s.handheld { 6 } else { 10 };
                let from = ig.idx.saturating_sub(2).min(rows.len().saturating_sub(take));
                menu_list(t, &rows, ig.idx, from..from + take, &GROUPS, css().mt(S5));
            }
        });
        let hints = css().abs().left(SAFE_X).right(SAFE_X).bottom(SAFE_Y).rigid().flex().center().gap(S7).h(H_L);
        t.el("hints hints-abs", hints.fs(T_XS).color(TEXT_2), |t| {
            if ig.load {
                let on_more = !ig.older && ig.li == FEATURED_STATES;
                hint(t, &[Btn::A], if on_more { "Otwórz" } else { "Wczytaj" });
                hint(t, &[Btn::B], if ig.older { "Wstecz" } else { "Menu gry" });
            } else {
                if let Some(row) = rows.get(ig.idx) {
                    menu_hint(t, row);
                }
                hint(t, &[Btn::B, Btn::Guide], "Wróć do gry");
            }
        });
    });
}

/// What A (or the cross) does on a menu's row in focus: changes a choice, flips a switch, or picks.
pub(crate) fn menu_hint(t: &mut Tree, row: &Row) {
    match row.value {
        _ if row.off => {}
        Value::Choice(_) => hint(t, &[Btn::Dpad], "Zmień"),
        Value::Switch(on) => hint(t, &[Btn::A], if on { "Wyłącz" } else { "Włącz" }),
        _ => hint(t, &[Btn::A], "Wybierz"),
    }
}

/// A menu's list (the game's, the system's): its rows from `shown`, one line each, a gap before each
/// group's first, and the row in focus's line under them all, as Settings says its help.
pub(crate) fn menu_list(t: &mut Tree, rows: &[Row], focus: usize, shown: std::ops::Range<usize>, groups: &[usize], extra: Css) {
    let shown = shown.start..shown.end.min(rows.len());
    t.el("ig-list", merge(css().grid(), extra), |t| {
        for i in shown.clone() {
            menu_row(t, &rows[i], i == focus, i > shown.start && groups.contains(&i));
        }
    });
    let help = rows.get(focus).map_or("", |r| r.help.as_str());
    t.text("ig-help", css().mt(S4).fs(T_XS).color(TEXT_2), help);
}

/// What is under a menu over the screen (the game's, the system menu): the
/// veil, solid where the menu is and fading out to the right, and the top
/// bar with where it is.
pub(crate) fn veil(t: &mut Tree, s: &State, crumb: &str) {
    t.el("ig-veil", css().abs().left(0.0).top(0.0).right(0.0).bottom(0.0).bg(BG.alpha(0x8c as f32 / 255.0)), |t| {
        t.leaf("ig-solid", css().abs().left(0.0).top(0.0).bottom(0.0).w(800.0).bg(BG));
        t.leaf("ig-fade", css().abs().left(800.0).top(0.0).bottom(0.0).w(320.0).gradient(90.0, BG, BG.alpha(0.0)));
    });
    let bar = css().abs().left(SAFE_X).right(SAFE_X).top(SAFE_Y).h(H_L).flex().center().gap(S7);
    t.el("topbar", bar, |t| {
        brand(t);
        t.text("crumb", css().fs(T_S).color(TEXT_2), crumb);
        status(t, s, css().ml_auto());
    });
}

/// A row of the menu, one line as a setting's (.ig-row): its icon, what it does, and its value at
/// the right; the one in focus white, one that cannot now dimmed, with nothing at its right; a
/// gap above the first of a group (.ig-gap).
pub(crate) fn menu_row(t: &mut Tree, row: &Row, focus: bool, gap: bool) {
    let mut style = css().flex().center().gap(S5).h(H_M).pad(0.0, S5).r(R_CONTROL).fs(T_S);
    if gap {
        style = style.mt(S4);
    }
    let quiet = match (focus, row.off) {
        (true, false) => {
            style = style.bg(TEXT).color(ON_TONE);
            ON_FOCUS_2
        }
        (true, true) => {
            style = style.bg(TEXT).color(Rgba::hex(0x0a0a0c).alpha(0x80 as f32 / 255.0));
            ON_FOCUS_2
        }
        (false, true) => {
            style = style.color(TEXT_3);
            TEXT_3
        }
        (false, false) => TEXT_2,
    };
    let class = format!(
        "ig-row{}{}{}",
        if gap { " ig-gap" } else { "" },
        if focus { " is-focus" } else { "" },
        if row.off { " is-off" } else { "" }
    );
    t.el(&class, style, |t| {
        let icon = css().rigid().flex();
        t.el("ig-ic", if focus || row.off { icon } else { icon.color(TEXT_2) }, |t| t.icon("", css(), row.icon, I_M));
        t.text("ig-k", css().grow(1.0).shrinks().ellipsis().fw(600.0), row.title);
        if row.off {
            return;
        }
        let v = css().shrinks().max_w(360.0).ellipsis().color(quiet);
        match &row.value {
            Value::None => {}
            Value::Text(value) => t.text("set-v", v, value),
            Value::Choice(value) if focus => crate::screens::settings::choice_in_focus(t, v, value),
            Value::Choice(value) => t.text("set-v set-choice", v, value),
            Value::Switch(on) => crate::screens::settings::switch(t, *on, focus),
            Value::Next(value) => {
                if !value.is_empty() {
                    t.text("set-v", v, value);
                }
                t.el("set-chev", css().rigid().flex().color(if focus { ON_FOCUS_2 } else { TEXT_3 }), |t| {
                    t.icon("", css(), "next", I_S);
                });
            }
        }
    });
}

/// Starsze stany among the load pane's states: as tall as a state's row, its icon on a tile, what it
/// opens and the line under it.
fn older_row(t: &mut Tree, line: &str, focus: bool, divider: bool) {
    let mut style = css().rel().flex().center().gap(S5).pad(S1, S5).r(R_CONTROL).fs(T_S);
    if focus {
        style = style.bg(TEXT).color(ON_TONE);
    }
    t.el(if focus { "row is-focus" } else { "row" }, style, |t| {
        if divider && !focus {
            t.leaf("", css().abs().left(S5).right(S5).top(-1.0).h(2.0).bg(HAIR));
        }
        ic(t, "history", Tone::None, false, css());
        t.el("row-t", css().grow(1.0).shrinks().grid().gap(S1), |t| {
            t.text("", css().ellipsis().fs(T_M).fw(700.0).lh(1.2), tr("Starsze stany"));
            t.text("", css().fs(T_XS).color(if focus { ON_FOCUS_2 } else { TEXT_2 }), line);
        });
    });
}

/// A new state of the game where it stands (no game host): its number.
fn save_state(s: &mut State, p: &Playing) -> u32 {
    let n = states(s, p).first().map_or(0, number).saturating_add(1);
    let wait = s.cloud.is_some();
    let state = Save { at: p.at.clone(), seed: 12 + (n % 4) as u8, wait, ..Save::new(SaveKind::State(n)) };
    s.saves_of(p.sys, p.title).push(state);
    n
}

/// The game's buttons (play's input): the Xbox button opens its menu; with LB it saves a state
/// without it, said in a notification (on the console the game host saves it, its note a moment
/// in the corner); the rest belong to the game.
pub fn play_input(s: &mut State, a: Action) -> bool {
    match a {
        Action::Guide => {
            s.ig = Ig::default();
            go(s, Screen::InGame);
            true
        }
        Action::QuickSave => {
            if let Some(p) = s.playing.clone().filter(|p| model::supports_states(p.sys) && !hard(s)) {
                let n = save_state(s, &p);
                let sub = trf("Przy {0} gry · {1}", &[&p.at, p.title]);
                s.toast(Art::Icon("save"), &quick_saved(n), &sub, Notice::Plain);
            }
            true
        }
        Action::GuideHold => false,
        _ => true,
    }
}

/// The menu's buttons (ingameInput).
pub fn input(s: &mut State, a: Action) -> bool {
    let Some(p) = s.playing.clone() else {
        return false;
    };
    if s.ig.load {
        let all = states(s, &p);
        let more = all.len() > FEATURED_STATES;
        // The rows shown: the newest and Starsze stany, or the older ones.
        let rows = match s.ig.older {
            true => all.len().saturating_sub(FEATURED_STATES),
            false => all.len().min(FEATURED_STATES) + usize::from(more),
        };
        let at = if s.ig.older { FEATURED_STATES + s.ig.li } else { s.ig.li };
        match a {
            Action::Up => s.ig.li = s.ig.li.saturating_sub(1),
            Action::Down => s.ig.li = (s.ig.li + 1).min(rows.saturating_sub(1)),
            Action::Back if s.ig.older => s.ig = Ig { older: false, li: FEATURED_STATES, ..s.ig },
            Action::Back => s.ig.load = false,
            Action::Guide => resume(s),
            Action::Accept if more && !s.ig.older && s.ig.li == FEATURED_STATES => s.ig = Ig { older: true, li: 0, ..s.ig },
            Action::Accept => {
                if let Some(save) = all.get(at) {
                    if s.host {
                        s.host_cmds.push_back(HostCmd::Load(number(save)));
                        go(s, Screen::Play);
                        return true;
                    }
                    if let Some(p) = s.playing.as_mut() {
                        p.at = save.at.clone();
                    }
                    resume(s);
                    let title = trf("Wczytano stan {0}", &[&number(save).to_string()]);
                    let sub = trf("Przy {0} gry · {1}", &[&save.at, p.title]);
                    s.toast(Art::Icon("history"), &title, &sub, Notice::Plain);
                }
            }
            _ => {}
        }
        return true;
    }
    let rows = rows(s, &p);
    if s.ig.idx == ROW_DISC && let Some((current, count)) = s.ig.discs {
        match a {
            Action::Left => s.ig.selected_disc = if s.ig.selected_disc == 1 { count } else { s.ig.selected_disc - 1 },
            Action::Right => s.ig.selected_disc = s.ig.selected_disc % count + 1,
            Action::Accept if s.ig.selected_disc != current => s.host_cmds.push_back(HostCmd::Disc(s.ig.selected_disc)),
            _ => s.ig.selected_disc = current,
        }
        if matches!(a, Action::Left | Action::Right | Action::Accept) {
            return true;
        }
    }
    match a {
        Action::Up => s.ig.idx = s.ig.idx.saturating_sub(1),
        Action::Down => s.ig.idx = (s.ig.idx + 1).min(rows.len() - 1),
        Action::Back | Action::Guide => resume(s),
        Action::Left | Action::Right | Action::Accept if s.ig.idx == ROW_SHADER => {
            let len = model::SHADERS.len();
            let now = s.setting("video.shader").unwrap_or(0);
            let next = (now + if a == Action::Left { len - 1 } else { 1 }) % len;
            s.set_setting("video.shader", next);
            if s.host {
                s.host_cmds.push_back(HostCmd::Shader(model::SHADERS[next].0));
            }
        }
        Action::Left | Action::Right | Action::Accept if s.ig.idx == ROW_SPEED => {
            let len = model::SPEEDS.len();
            s.speed = (s.speed + if a == Action::Left { len - 1 } else { 1 }) % len;
            if s.host {
                s.host_cmds.push_back(HostCmd::Speed(model::SPEEDS[s.speed].0));
            }
        }
        Action::Left | Action::Right | Action::Accept if s.ig.idx == ROW_PERF => {
            let on = !perf_on(s);
            s.set_setting("video.perf", usize::from(on));
            if s.host {
                s.host_cmds.push_back(HostCmd::Perf(on));
            }
        }
        Action::Accept => {
            let row = &rows[s.ig.idx];
            if row.off {
                return true;
            }
            match s.ig.idx {
                0 => resume(s),
                1 if s.host => s.host_cmds.push_back(HostCmd::Save),
                1 => {
                    let n = save_state(s, &p);
                    let sub = trf("Przy {0} gry · {1}", &[&p.at, p.title]);
                    s.toast(Art::Icon("save"), &trf("Stan {0} zapisany", &[&n.to_string()]), &sub, Notice::Plain);
                }
                2 => s.ig = Ig { load: true, li: 0, older: false, ..s.ig },
                3 => {
                    s.modal = Some(Modal::IgReset);
                    s.focus = 1;
                }
                ROW_PLAYERS => crate::screens::players::open(s),
                i if i == ROW_SLEEP + usize::from(s.ig.discs.is_some()) => crate::screens::sleep_now(s),
                _ => leave(s, &p),
            }
        }
        _ => return !matches!(a, Action::GuideHold),
    }
    true
}

/// Back to the game.
pub(crate) fn resume(s: &mut State) {
    if s.host {
        s.host_cmds.push_back(HostCmd::Resume);
    }
    go(s, Screen::Play);
}

/// Out of the game: its Quick Resume where it is now (none in hardcore),
/// and Start.
pub(crate) fn leave(s: &mut State, p: &Playing) {
    // On the console the host keeps it, and Start comes when it has ended.
    if s.host {
        s.host_cmds.push_back(HostCmd::Quit);
        s.left_game = true;
        return;
    }
    let resume = model::supports_states(p.sys) && !hard(s);
    if resume {
        let saves = s.saves_of(p.sys, p.title);
        match saves.iter_mut().find(|x| x.kind == SaveKind::Qr) {
            Some(qr) => qr.at = p.at.clone(),
            None => saves.insert(0, Save { at: p.at.clone(), seed: p.seed, ..Save::new(SaveKind::Qr) }),
        }
    }
    go(s, Screen::Home);
    let title = tr(if resume { "Quick Resume zapisany" } else { "Gra zakończona" });
    let sub = format!("{} · {}", p.title, trf("Grano {0}", &[&p.at]));
    s.toast(Art::Game(p.sys, p.title), title, &sub, Notice::Plain);
}

/// Starting over, asked first (the ig-reset modal).
pub fn modal(t: &mut Tree, s: &State) {
    let frame = css().abs().left_pct(0.5).top_pct(0.5).translate_own(-0.5, -0.5).w(1040.0).grid();
    let cols = vec![taffy::prelude::length(128.0), taffy::prelude::fr(1.0)];
    t.el("modal", frame.cols(cols).gap(S7).items(AlignItems::START).pad(S8, S8).r(R_PANEL).bg(SURFACE), |t| {
        ic(t, "restart", Tone::Danger, true, css());
        t.el("", css(), |t| {
            t.text("h-m", h_m(), tr("Zacząć od nowa?"));
            let why = tr("Gra wróci do ekranu tytułowego. Przepadnie to, czego nie zapisała sama gra ani stan.");
            t.text("lead", lead().mt(S3), why);
            opts_on(t, css().mt(S6), &[(tr("Zacznij od nowa"), "", None), (tr("Wróć do menu"), "", None)], s.focus, BG);
            let hints = css().rigid().flex().center().gap(S7).h(H_L).mt(S5).fs(T_XS).color(TEXT_2);
            t.el("hints modal-hints", hints, |t| {
                hint(t, &[Btn::A], "Wybierz");
                hint(t, &[Btn::B], "Wróć do menu");
            });
        });
    });
}

/// Its buttons (modalPick): up and down between the two, A picks, B closes.
pub fn modal_input(s: &mut State, a: Action) -> bool {
    match a {
        Action::Up | Action::Down => s.focus = usize::from(a == Action::Down),
        Action::Back => s.modal = None,
        Action::Accept => {
            s.modal = None;
            if s.focus == 0 && s.host {
                s.host_cmds.push_back(HostCmd::Reset);
                go(s, Screen::Play);
            } else if s.focus == 0
                && let Some(p) = s.playing.as_mut()
            {
                p.at = "0 min".to_owned();
                let title = p.title;
                go(s, Screen::Play);
                s.toast(Art::Icon("restart"), tr("Gra od nowa"), title, Notice::Plain);
            }
        }
        _ => return false,
    }
    true
}
