//! A game's page (gameHtml and gameInput in makieta.js), opened with Menu on
//! a game: its cover and the A action, and three tabs under LB and RB, about
//! the game, its saves and its achievements. B goes back where Menu was
//! pressed. Also the two modals of its saves: two saves that disagree, and
//! deleting one.

use crate::batch::Rgba;
use crate::input::Action;
use crate::model::{self, Art, GameView, Modal, Save, SaveKind, Screen, State, tr, trf, zapisy};
use crate::model::Tone as Notice;
use crate::screens::common::*;
use crate::screens::go;
use crate::ui::*;

const TABS: [&str; 3] = ["O grze", "Zapisy", "Osiągnięcia"];

/// The page's tabs: on the console's own run Osiągnięcia only for a console whose achievements the game
/// host judges.
fn shown_tabs(s: &State, sys: &str) -> &'static [&'static str] {
    if live(s) && !model::RA_CONSOLES.contains(&sys) { &TABS[..2] } else { &TABS }
}

/// Whether the sets are real ones (sold's), not the mockup's.
fn live(s: &State) -> bool {
    s.console || s.handheld
}

/// Asks sold for the open game's set, on the console: for a console the game host judges, while one is logged
/// in. It comes back in network::heard.
pub(crate) fn ask_set(s: &mut State) {
    let Some(g) = s.game.filter(|_| s.net && s.ra.is_some() && model::RA_CONSOLES.contains(&s.game.map_or("", |g| g.sys))) else {
        return;
    };
    if let Some(file) = model::file_of(g.sys, g.title) {
        s.net_asks.push(crate::model::NetAsk::RaSet { sys: g.sys, title: g.title, file: file.to_owned() });
    }
}
/// Badges in a row, and from one row to the next (a badge and the gap).
const BADGE_COLS: usize = 8;
const BADGE_PITCH: f32 = 144.0;

/// Badges in a row here: fewer in a handheld's narrower page.
fn badge_cols(s: &State) -> usize {
    if s.handheld { 6 } else { BADGE_COLS }
}
/// The other console a save in the cloud can come from.
const OTHER_SOL: &str = "Sol w sypialni";

/// Opens a game's page, from where B will lead back to (openGame).
pub fn open(s: &mut State, sys: &'static str, title: &'static str, back: Screen) {
    s.game = Some(GameView { sys, title, back, tab: 0, idx: 0 });
    (s.ra_no_set, s.ra_unfetched) = (false, false);
    ask_set(s);
    go(s, Screen::Game);
    // On the console, saves the cloud has another version of: which to keep, asked at once.
    if s.console && s.cloud.is_some() {
        s.conflict = crate::games::conflicts(sys, title);
        if !s.conflict.is_empty() {
            s.modal = Some(Modal::SaveConflict);
            s.focus = 0;
        }
    }
}

/// Whether the game can be resumed: suspended, and not in hardcore with a
/// set (no states then).
fn resumes(s: &State, g: &GameView) -> bool {
    resumes_game(s, g.sys, g.title)
}

/// Whether a game starts where its Quick Resume left it (gameResumes): not in hardcore with a set.
pub(crate) fn resumes_game(s: &State, sys: &str, title: &str) -> bool {
    let rec = model::recent().iter().find(|r| r.sys == sys && r.title == title);
    rec.is_some_and(|r| r.qr) && s.history && !(s.ra_hardcore() && !s.ra_no_set)
}

/// Y on a card with a Quick Resume (Start, the Library): the game from its title screen, asked
/// first as on its page (GameFresh), which goes on from the card it was asked on (startOver).
pub fn start_over(s: &mut State, sys: &'static str, title: &'static str) {
    s.game = Some(GameView { sys, title, back: s.screen, tab: 0, idx: 0 });
    (s.modal, s.focus) = (Some(Modal::GameFresh), 1);
}

pub fn build(t: &mut Tree, s: &State) {
    let Some(g) = s.game else {
        return;
    };
    let sys = model::system_by_id(g.sys);
    let Some(game) = model::game(g.sys, g.title) else {
        return;
    };
    // On the console's own run a set is sold's, once it has come; never the mockup's.
    let has_set = s.ra.is_some() && !s.ra_no_set && (!live(s) || s.ra_sets.contains_key(&(g.sys, g.title)));
    let set = s.ra_set(g.sys, g.title);
    let saves = s.saves(g.sys, g.title);
    let counts = [
        String::new(),
        if saves.is_empty() { String::new() } else { saves.len().to_string() },
        if has_set { format!("{}/{}", set.iter().filter(|(_, on)| *on).count(), set.len()) } else { String::new() },
    ];
    let resume = resumes(s, &g);
    let fav = s.favs.contains(&(g.sys, g.title));
    let slow = model::slow_game(s.handheld, g.sys, g.title);
    t.el("sect", css().fill().clip().bg(BG), |t| {
        t.wave(Rgba::hex(0x071a1e).mix(Rgba::hex(sys.hue), 0.46));
        let bar = css().abs().left(SAFE_X).right(SAFE_X).top(SAFE_Y).h(H_L).flex().center().gap(S7);
        t.el("topbar", bar, |t| {
            brand(t);
            t.text("crumb", css().fs(T_S).color(TEXT_2), if g.back == Screen::Home { "Start" } else { "Biblioteka" });
            let tabs = css().flex().center().gap(S1).h(H_L).pad(0.0, S2).r(R_PILL).bg(VEIL);
            t.el("tabs", tabs, |t| {
                let bumper = |b: Btn| Css { bg: None, ..g_css(b).ml(S2).mr(S2).color(TEXT_3) };
                btn_as(t, Btn::Lb, bumper(Btn::Lb));
                for (i, name) in shown_tabs(s, g.sys).iter().enumerate() {
                    let on = i == g.tab;
                    let mut tab = css().grid().place_center().h(H_S).pad(0.0, S5).r(R_PILL).fs(T_S).fw(600.0).color(TEXT_2);
                    tab = tab.cols(vec![taffy::prelude::auto(), taffy::prelude::auto()]);
                    if on {
                        tab = tab.bg(VEIL_ON).color(TEXT);
                    }
                    t.el(if on { "tab is-on" } else { "tab" }, tab, |t| {
                        t.anon(tr(name));
                        if !counts[i].is_empty() {
                            t.text("tab-n", css().ml(S2).fw(400.0).color(if on { TEXT_2 } else { TEXT_3 }), &counts[i]);
                        }
                    });
                }
                btn_as(t, Btn::Rb, bumper(Btn::Rb));
            });
            status(t, s, css().ml_auto());
        });
        let side = if s.handheld { 360.0 } else { 488.0 };
        let cols = vec![taffy::prelude::length(side), taffy::prelude::minmax(taffy::prelude::length(0.0), taffy::prelude::fr(1.0))];
        t.el("gp", css().abs().left(SAFE_X).right(SAFE_X).top(TOP).bottom(BOTTOM).grid().cols(cols).gap(S8), |t| {
            t.el("gp-side", css().col().items(AlignItems::FLEX_START).gap(S5), |t| {
                // The cover takes the console's box shape, at most 488 wide and 560 tall.
                let h = (if s.handheld { 440.0f32 } else { 560.0 }).min((side * sys.tile / 216.0).round());
                let w = (h * 216.0 / sys.tile).round();
                t.el("gp-cover", css().rel().rigid().size(w, h).r(R_PANEL).clip(), |t| cover_lg(t, g.sys, g.title, game.img, (488, 560)));
                if g.tab == 0 {
                    let cta = css().flex().center().justify(JustifyContent::CENTER).gap(S3).w(w).h(H_L).pad4(0.0, S6, 0.0, S3);
                    let cta = cta.r(R_PILL).fs(T_S).fw(700.0).nowrap();
                    t.el("cta", cta.bg(TEXT).color(ON_TONE), |t| {
                        btn_as(t, Btn::A, g_css(Btn::A).bg(ON_TONE).color(TEXT));
                        t.text("", css(), if resume { tr("Wznów") } else { "Graj" });
                    });
                }
            });
            t.el("gp-main", css().col().shrinks().min_h(0.0), |t| {
                // Its title screen beside its name, where the page has room; with no description `about` shows it.
                let screen = (s.covers && g.tab == 0 && game.about.is_some()).then(|| title_screen(g.sys, g.title)).flatten();
                t.el("gp-head", css().flex().items(AlignItems::FLEX_START).gap(S6), |t| {
                    t.el("gp-heading", css().col().grow(1.0).shrinks(), |t| {
                        t.text("eyebrow", css().fs(T_XS).fw(700.0).color(TEXT_2), &format!("{} · {}", sys.name, tr(sys.epic)));
                        t.text("h-l", h_l().mt(S2), g.title);
                        let meta = model::game_meta(game);
                        let meta_css = css().mt(S4).fs(T_XS).color(TEXT_2);
                        t.text("game-meta", if meta.is_empty() { meta_css.none() } else { meta_css }, &meta);
                        let states: Vec<(&str, Tone, &str)> = [
                            resume.then_some((tr("Quick Resume: zawieszona"), Tone::None, "pause")),
                            fav.then_some((tr("Galeria Sław"), Tone::None, "star")),
                            slow.map(|why| (why, Tone::Accent, "warn")),
                        ]
                        .into_iter()
                        .flatten()
                        .collect();
                        if g.tab == 0 && !states.is_empty() {
                            t.el("states", css().flex().wrap().gap(S3).mt(S5), |t| {
                                for (label, tone, icon) in states {
                                    pill(t, label, tone, Some(icon), false, "");
                                }
                            });
                        }
                    });
                    if let Some(path) = screen {
                        shot(t, if s.handheld { 140.0 } else { 150.0 }, g.sys, &path);
                    }
                });
                // About: a column, so that the description gives up the height the facts need.
                let body = css().grow(1.0).min_h(0.0).mt(S6);
                t.el("gp-body", if g.tab == 0 { body.col() } else { body }, |t| match g.tab {
                    0 => about(t, s, &g, game, &saves, has_set.then_some(&set)),
                    1 => saves_tab(t, s, &g, &saves),
                    _ => cheevos(t, s, &g, &set, has_set, sys.hue),
                });
            });
        });
        let hints = css().abs().left(SAFE_X).right(SAFE_X).bottom(SAFE_Y).rigid().flex().center().gap(S7).h(H_L);
        t.el("hints hints-abs", hints.fs(T_XS).color(TEXT_2), |t| {
            match g.tab {
                0 => {
                    hint(t, &[Btn::A], if resume { tr("Wznów") } else { "Graj" });
                    // From the title screen instead, asked first (GameFresh).
                    if resume {
                        hint(t, &[Btn::Menu], tr("Zacznij od nowa"));
                    }
                    hint(t, &[Btn::X], if fav { tr("Usuń z ulubionych") } else { "Ulubiona" });
                    if sys.tables {
                        hint(t, &[Btn::Y], tr("Dopasuj grę"));
                    }
                }
                1 => {
                    if let Some(save) = saves.get(g.idx) {
                        let what = match save.kind {
                            SaveKind::Qr => tr("Wznów"),
                            SaveKind::Sram => "Graj",
                            SaveKind::State(_) | SaveKind::Copy => "Wczytaj",
                        };
                        hint(t, &[Btn::A], what);
                        hint(t, &[Btn::Y], tr("Usuń"));
                    }
                }
                _ if s.ra.is_none() => hint(t, &[Btn::A], "Zaloguj"),
                _ if has_set => hint(t, &[Btn::Dpad], "Wybierz"),
                _ => {}
            }
            hint(t, &[Btn::Lb, Btn::Rb], tr("Zakładki"));
            hint(t, &[Btn::B], "Wstecz");
        });
    });
}

/// One of its pictures of the game itself, in the shape of the console's picture.
fn shot(t: &mut Tree, high: f32, sys: &str, path: &str) {
    let (w, h) = model::system_by_id(sys).res;
    let wide = high * f32::from(w) / f32::from(h);
    t.el("gp-shot", css().rigid().size(wide, high).r(R_CONTROL).clip().bg(BLACK), |t| {
        t.picture("", css().w_full().h_full(), Picture { path: path.to_owned(), fit: Fit::Cover(0.5, 0.5), shrink: None });
    });
}

/// Its title screen and a frame of play (libretro-thumbnails).
fn shots(t: &mut Tree, s: &State, sys: &str, paths: &[String]) {
    let high = if s.handheld { 196.0 } else { 240.0 };
    t.el("gp-shots", css().flex().gap(S4), |t| {
        for path in paths {
            shot(t, high, sys, path);
        }
    });
}

/// A card's game's title screen, of the pictures it has.
fn title_screen(sys: &str, title: &str) -> Option<String> {
    let in_title = |p: &&String| std::path::Path::new(p.as_str()).parent().is_some_and(|d| d.ends_with("title"));
    crate::games::known_of(sys, title)?.shots.iter().find(in_title).cloned()
}

/// Past this a description takes the smaller text on a TV: at T_S six lines hold it, all that is left
/// over the most facts there can be.
const LONG_ABOUT: usize = 520;

/// About the game: its description or what it looks like (else where to write one), and the facts.
fn about(t: &mut Tree, s: &State, g: &GameView, game: &crate::fixture::Game, saves: &[Save], set: Option<&Vec<(model::Cheevo, bool)>>) {
    // A card's game: whether the tables know it, where its description is from.
    let known = crate::games::known_of(g.sys, g.title);
    match game.about {
        Some(text) => {
            let size = if s.handheld || text.chars().count() > LONG_ABOUT { T_XS } else { T_S };
            t.text("gp-about", css().max_w(MEASURE_L).fs(size).lh(1.4).min_h(0.0).fit_h(), text);
            // Where the description is from; libretro-database's licence asks for it.
            let source = match known.as_ref().map(|k| k.about_source.as_str()) {
                Some("gametdb") => tr("Opis: GameTDB").to_owned(),
                Some("launchbox") => tr("Opis: LaunchBox Games Database").to_owned(),
                // The owner's own words credit no one.
                Some("own") => String::new(),
                Some(_) => tr("Opis: libretro-database (CC BY-SA 4.0)").to_owned(),
                None => String::new(),
            };
            if !source.is_empty() {
                t.text("gp-source", css().rigid().mt(S3).fs(T_XS).color(TEXT_3), &source);
            }
        }
        None if s.covers && known.as_ref().is_some_and(|k| !k.shots.is_empty()) => {
            shots(t, s, g.sys, known.as_ref().map_or(&[], |k| &k.shots));
        }
        None => {
            // The mockup's leads to the web panel, which cannot write descriptions yet: not the console's.
            let line = if known.is_some() || s.console { "" } else { tr(" Dopiszesz go w WebUI, przy tej grze w bibliotece.") };
            // .gp-body > .tip:first-child: no room above it.
            tip_as(t, "tip", "edit", Tone::None, &[(tr("Ta gra nie ma jeszcze opisu."), bold()), (line, None)], tip_css("tip").mt(0.0));
        }
    }
    let how = match g.sys {
        "nds" => tr("No-Intro, po kodzie gry lub nazwie"),
        sys if crate::games::disc_system(sys) => tr("Redump, po numerze płyty"),
        _ => tr("No-Intro, po sumie CRC"),
    };
    let cheevos = match (s.ra.is_some(), set) {
        // An empty fact is not shown: a console whose achievements are not judged yet, a set still coming.
        _ if live(s) && !model::RA_CONSOLES.contains(&g.sys) => String::new(),
        (false, _) => tr("Bez konta RA").to_owned(),
        (true, Some(set)) => trf("{0} z {1}", &[&set.iter().filter(|(_, on)| *on).count().to_string(), &set.len().to_string()]),
        (true, None) if live(s) && !s.ra_no_set => String::new(),
        (true, None) => tr("Brak dla tej wersji").to_owned(),
    };
    let facts = [
        ("Wydawca", game.publisher.to_owned()),
        ("Wersja", model::version_of(game.name)),
        ("Rozpoznana", match &known {
            // No tables to know it by: nothing to say.
            _ if !model::system_by_id(g.sys).tables => "",
            Some(k) if k.chosen && k.known => tr("Dopasowana ręcznie"),
            Some(k) if k.chosen => tr("Nie: spoza bazy, z wyboru"),
            Some(k) if !k.known => tr("Nie: tytuł z nazwy pliku"),
            _ => how,
        }.to_owned()),
        // Every game played, not only Start's (recent): the game host's own count.
        (tr("Czas gry"), model::time_of(g.sys, g.title).filter(|_| s.history).map_or_else(|| tr("Jeszcze nie grana").to_owned(), model::played)),
        (tr("Ostatnio"), model::days_since(g.sys, g.title).filter(|_| s.history).map_or(String::new(), model::ago)),
        ("Zapisy", match g.sys {
            "psp" => "Memory Stick".to_owned(),
            _ if saves.is_empty() => "Brak".to_owned(),
            _ => saves.len().to_string(),
        }),
        (tr("Osiągnięcia"), cheevos),
    ];
    let cols = vec![taffy::prelude::minmax(taffy::prelude::length(0.0), taffy::prelude::fr(1.0)); if s.handheld { 4 } else { 3 }];
    let space = if s.handheld { S5 } else { S7 };
    t.el("gp-facts", css().rigid().grid().cols(cols).gap2(S5, S6).mt(space), |t| {
        for (k, v) in facts.iter().filter(|(_, v)| !v.is_empty()) {
            t.el("", css(), |t| {
                t.text("", css().fs(T_XS).color(TEXT_3), k);
                t.text("", css().mt(S1).fs(if s.handheld { T_XS } else { T_S }), v);
            });
        }
    });
}

/// The saves: the cloud's line, then the saves as rows, the one in focus white.
/// The saves the page shows at once (savesTab's window); the rest come into
/// view as the focus moves.
const SAVES_ROWS: usize = 5;

fn saves_tab(t: &mut Tree, s: &State, g: &GameView, saves: &[Save]) {
    if g.sys == "psp" {
        let note = tr("Zapisuj i wczytuj grę z jej menu. Zapisy na karcie Memory Stick należą do Twojego profilu. PSP nie obsługuje Quick Resume ani stanów.");
        t.text("empty-note", css().pad(S6, S6).r(R_PANEL).bg(SURFACE).fs(T_S).color(TEXT_2), note);
        return;
    }
    let hard = s.ra_hardcore() && !s.ra_no_set;
    let waiting = saves.iter().filter(|x| x.wait).count();
    let (icon, line) = match &s.cloud {
        _ if g.sys == "gamecube" => ("cloudOff", tr("Wspólna karta pamięci GameCube jest tylko w pełnej kopii zapasowej.").to_owned()),
        None => ("cloudOff", tr("Chmura wyłączona. Włączysz ją w Ustawienia › Zapisy i chmura.").to_owned()),
        Some(name) if waiting > 0 => ("cloudUp", trf("{0} · na wysłanie po następnej grze: {1}", &[name, &zapisy(waiting)])),
        Some(name) => ("cloud", trf("{0} · wszystkie zapisy są w chmurze", &[name])),
    };
    t.el("gp-line", css().flex().center().gap(S3).h(H_S).mb(S3).fs(T_XS).color(TEXT_2), |t| {
        t.icon("", css(), icon, I_S);
        t.text("", css(), &line);
    });
    if saves.is_empty() {
        let none = if s.handheld {
            tr("Brak zapisów. Quick Resume zapisze grę sam po wyjściu, a stany zapiszesz pod przyciskiem Menu.")
        } else { tr("Brak zapisów. Quick Resume zapisze grę sam, gdy z niej wyjdziesz, a stany zapiszesz w menu gry pod przyciskiem Xbox.") };
        t.text("empty-note", css().pad(S6, S6).r(R_PANEL).bg(SURFACE).fs(T_S).color(TEXT_2), none);
        return;
    }
    // A window of SAVES_ROWS around the row in focus: a game keeps every state saved.
    let take = if s.handheld { 3 } else { SAVES_ROWS };
    let from = g.idx.saturating_sub(2).min(saves.len().saturating_sub(take));
    t.el("group", css().pad(S2, S2).r(R_PANEL).bg(SURFACE), |t| {
        for (i, save) in saves.iter().enumerate().skip(from).take(take) {
            let off = hard && save.kind != SaveKind::Sram;
            save_row(t, s, (g.sys, g.title), save, i == g.idx, off, false, i > from && i != g.idx + 1);
        }
    });
    if hard {
        let text = tr(" W tej grze nie ma Quick Resume ani stanów; zapis z gry działa jak zawsze.");
        tip(t, "tip", "trophy", Tone::None, &[(tr("Tryb hardcore."), bold()), (text, None)], css());
    }
}

/// A save as a row (saveRow), the one in focus white; off: not now (hardcore);
/// bare: without where it is (the cloud), as the menu in a game shows it;
/// divider: the rule above it, which the row in focus and the one after it
/// leave out.
#[allow(clippy::too_many_arguments)]
pub fn save_row(
    t: &mut Tree,
    s: &State,
    (sys, title): (&str, &str),
    save: &Save,
    focus: bool,
    off: bool,
    bare: bool,
    divider: bool,
) {
    let game = model::game(sys, title);
    let rec = model::recent().iter().find(|r| r.sys == sys && r.title == title);
    // In the game's menu (bare) as tall as its lines, as the menu's rows (.ig-list .row).
    let row = css().rel().flex().center().gap(S5).r(R_CONTROL).fs(T_S);
    let mut row = if bare { row.pad(S1, S5) } else { row.min_h(H_2XL).pad(S2, S5) };
    if focus {
        row = row.bg(TEXT).color(if off { Rgba::hex(0x0a0a0c).alpha(0x80 as f32 / 255.0) } else { ON_TONE });
    } else if off {
        row = row.color(TEXT_3);
    }
    let class = format!("row{}{}", if focus { " is-focus" } else { "" }, if off { " is-off" } else { "" });
    t.el(&class, row, |t| {
        if divider && !focus {
            t.leaf("", css().abs().left(S5).right(S5).top(-1.0).h(2.0).bg(HAIR));
        }
        if save.kind == SaveKind::Sram {
            ic(t, "save", Tone::None, false, css());
        } else {
            let path = match (&save.frame, save.kind, game.and_then(|g| g.snap.map(|_| g.img))) {
                (Some(frame), ..) => frame.clone(),
                (None, SaveKind::Qr, Some(img)) => format!("snap/{img}.webp"),
                _ => format!("shots/{sys}-{}.webp", save.seed),
            };
            t.el("gp-thumb", css().rigid().size(112.0, 84.0).r(R_CONTROL).clip().bg(BLACK), |t| {
                t.picture("", css().w_full().h_full(), Picture { path, fit: Fit::Cover(0.5, 0.5), shrink: None });
            });
        }
        let (title, what) = match save.kind {
            SaveKind::Qr => (
                tr("Quick Resume").to_owned(),
                trf(
                    "Grano {0} · {1}",
                    &[&save.at, tr(if rec.is_some_and(|r| r.ram) && s.in_ram { "wraca od razu" } else { "wczytanie z karty" })],
                ),
            ),
            SaveKind::Sram if save.card => {
                let label = if sys == "dc" { "Karta VMU" } else { "Zapis z gry" };
                (tr(label).to_owned(), trf("Zapisuje go sama gra na karcie pamięci · {0}", &[&save.size]))
            }
            SaveKind::Sram => (tr("Zapis z gry").to_owned(), trf("Zapisuje go sama gra, jak bateria w kartridżu · {0}", &[&save.size])),
            SaveKind::State(n) => (trf("Stan {0}", &[&n.to_string()]), trf("Zapisany przy {0} gry", &[&save.at])),
            SaveKind::Copy => (tr("Kopia zapisu").to_owned(), trf("Grano {0} · {1}", &[&save.at, &save.from])),
        };
        t.el("row-t", css().grow(1.0).shrinks().grid().gap(S1), |t| {
            t.text("", css().ellipsis().fs(T_M).fw(700.0).lh(1.2), &title);
            t.text("", css().fs(T_XS).color(if focus { ON_FOCUS_2 } else { TEXT_2 }), &what);
        });
        let cloud = if bare {
            None
        } else if off {
            Some((tr("wyłączone w hardcore"), None))
        } else if s.cloud.is_none() {
            None
        } else if save.wait {
            Some((tr("czeka na wysłanie"), Some("cloudUp")))
        } else {
            Some((tr("w chmurze"), Some("cloud")))
        };
        if let Some((label, icon)) = cloud {
            let mut p = pill_css(true, icon.is_some()).rigid();
            if focus {
                p = p.bg(Rgba::hex(0x0a0a0c).alpha(0x1a as f32 / 255.0)).color(ON_TONE);
            }
            t.el("pill pill-sm", p, |t| {
                if let Some(icon) = icon {
                    t.icon("", css(), icon, I_S);
                }
                t.anon(label);
            });
        }
    });
}

/// The achievements: how many and how many points, a bar, the badges (eight
/// to a row, two rows in view) and the one in focus.
fn cheevos(t: &mut Tree, s: &State, g: &GameView, set: &[(model::Cheevo, bool)], has_set: bool, hue: u32) {
    let Some((user, _)) = &s.ra else {
        let line = tr(", a gry zaczną zbierać osiągnięcia. A otworzy logowanie; to samo jest w Ustawienia › RetroAchievements.");
        tip_as(t, "tip", "trophy", Tone::None, &[(tr("Zaloguj się do RetroAchievements"), bold()), (line, None)], tip_css("tip").mt(0.0));
        return;
    };
    if s.ra_unfetched {
        let line = tr(" Pobierze się sam, gdy konsola będzie w sieci, a osiągnięcia zadziałają potem także bez niej.");
        tip_as(t, "tip", "download", Tone::None, &[(tr("Zestaw tej gry nie jest jeszcze pobrany."), bold()), (line, None)], tip_css("tip").mt(0.0));
        return;
    }
    if !has_set && live(s) && !s.ra_no_set {
        return;
    }
    if !has_set {
        let line = tr(" RetroAchievements rozpoznaje grę po sumie pliku, więc zrzut z innego regionu albo z poprawkami może ich nie mieć. Zestaw jest zwykle dla wersji z No-Intro albo Redump.");
        tip_as(t, "tip", "info", Tone::None, &[(tr("Ta wersja gry nie ma osiągnięć."), bold()), (line, None)], tip_css("tip").mt(0.0));
        return;
    }
    let done: Vec<_> = set.iter().filter(|(_, on)| *on).collect();
    let pts = |list: &mut dyn Iterator<Item = &(model::Cheevo, bool)>| list.map(|((_, _, p), _)| *p).sum::<u32>();
    let i = g.idx.min(set.len() - 1);
    let per_row = badge_cols(s);
    let rows = set.len().div_ceil(per_row);
    let row_off = (i / per_row).saturating_sub(1).min(rows.saturating_sub(2));
    t.el("gp-ra-sum", css().flex().items(AlignItems::BASELINE).gap(S4), |t| {
        t.text("gp-ra-n", css().fs(T_M).fw(700.0), &trf("{0} z {1}", &[&done.len().to_string(), &set.len().to_string()]));
        let mode = if s.ra_hardcore() { "hardcore" } else { tr("zwykły") };
        let (got, all) = (pts(&mut done.iter().copied()).to_string(), pts(&mut set.iter()).to_string());
        let line = trf("{0} z {1} pkt · tryb {2} · {3}", &[&got, &all, mode, user]);
        t.text("", css().fs(T_XS).color(TEXT_2), &line);
    });
    let share = done.len() as f32 / set.len() as f32;
    let track = css().w_full().h(8.0).mt(S4).mb(S3).r(R_PILL).bg(Rgba::hex(0xffffff).alpha(0x2e as f32 / 255.0)).clip();
    t.el("loadbar", track, |t| t.leaf("", css().w_pct(share).h_full().r(R_PILL).bg(TEXT)));
    let clip = css().h(2.0 * 128.0 + S4 + 2.0 * S3).mx(-S3).pad(S3, S3).clip();
    t.el("badges-clip", clip, |t| {
        let cols = vec![taffy::prelude::length(128.0); per_row];
        let grid = css().grid().cols(cols).gap(S4).translate(0.0, -(row_off as f32) * BADGE_PITCH).motion(Motion::Track("ra".into()));
        t.el("badges", grid, |t| {
            let hue = Rgba::hex(hue);
            for (k, (_, on)) in set.iter().enumerate() {
                let mut badge = css().grid().place_center().size(128.0, 128.0).r(R_CONTROL);
                badge = if *on { badge.gradient(150.0, hue, hue.mix(BLACK, 0.6)).color(TEXT) } else { badge.bg(SURFACE_2).color(TEXT_3) };
                if k == i {
                    badge = badge.outline(4.0, 4.0, FOCUS);
                }
                let class = format!("badge{}{}", if *on { " is-on" } else { "" }, if k == i { " is-focus" } else { "" });
                // A large set's badges far from the focus are never seen: their boxes only.
                let near = (k / per_row).abs_diff(row_off) <= 2;
                t.el(&class, badge, |t| {
                    if !near {
                    } else if *on {
                        t.icon("", css(), ["trophy", "medal", "star"][k % 3], I_XL);
                    } else {
                        t.icon("", css(), "lock", I_L);
                    }
                });
            }
        });
    });
    let ((name, what, p), on) = set[i];
    t.el("gp-cheevo", css().mt(S4), |t| {
        t.text("", css().fs(T_M).fw(700.0).lh(1.2), name);
        let state = if on { tr("odblokowane") } else { tr("do zdobycia") };
        t.text("", css().mt(S1).fs(T_XS).color(TEXT_2), &trf("{0} · {1} pkt · {2}", &[what, &p.to_string(), state]));
    });
}

/// The modals of the saves: a choice of two, with its buttons.
pub fn modal(t: &mut Tree, s: &State, which: Modal) {
    let Some(g) = s.game else {
        return;
    };
    let saves = s.saves(g.sys, g.title);
    let frame = css().abs().left_pct(0.5).top_pct(0.5).translate_own(-0.5, -0.5).w(1040.0).grid();
    let cols = vec![taffy::prelude::length(128.0), taffy::prelude::fr(1.0)];
    t.el("modal", frame.cols(cols).gap(S7).items(AlignItems::START).pad(S8, S8).r(R_PANEL).bg(SURFACE), |t| {
        let (icon, tone, title, lead_text, rows, close) = match which {
            // The console's own: sold keeps no console's name or play time of the cloud's version.
            Modal::SaveConflict if !s.conflict.is_empty() => {
                let here = saves.iter().find(|x| x.kind == SaveKind::Qr).map_or(String::new(), |x| x.at.clone());
                let lead_text = tr("W chmurze jest inny zapis tej gry, z innej konsoli. Który ma zostać? Drugi zostanie jako kopia w zapisach.");
                let here = if here.is_empty() { tr("Zapis z tej konsoli").to_owned() } else { trf("Grano {0}", &[&here]) };
                let rows = [(tr("Z chmury").to_owned(), tr("Zapis z innej konsoli").to_owned()), (tr("Z tej konsoli").to_owned(), here)];
                ("cloud", Tone::None, tr("Dwa różne zapisy").to_owned(), lead_text.to_owned(), rows, tr("Zdecyduję później"))
            }
            Modal::SaveConflict => {
                let here = saves.iter().find(|x| x.kind == SaveKind::Qr).map_or("3 h 12 min".to_owned(), |x| x.at.clone());
                let lead_text = trf(
                    "W chmurze jest inny zapis tej gry, z konsoli „{0}”. Który ma zostać? Drugi zostanie jako kopia w zapisach.",
                    &[tr(OTHER_SOL)],
                );
                let cloud = (tr("Z chmury").to_owned(), trf("Grano {0} · {1}", &["4 h 20 min", tr(OTHER_SOL)]));
                let rows = [cloud, (tr("Z tej konsoli").to_owned(), trf("Grano {0}", &[&here]))];
                ("cloud", Tone::None, tr("Dwa różne zapisy").to_owned(), lead_text, rows, tr("Zdecyduję później"))
            }
            // Starting over while a Quick Resume waits: leaving the game will replace it.
            Modal::GameFresh => {
                let at = saves.iter().find(|x| x.kind == SaveKind::Qr).map_or(String::new(), |x| x.at.clone());
                let lead_text = if at.is_empty() {
                    tr("Gra ruszy od ekranu tytułowego. Quick Resume zostanie zastąpiony, gdy z niej wyjdziesz; zapis gry zostaje.").to_owned()
                } else {
                    trf("Gra ruszy od ekranu tytułowego. Quick Resume (grano {0}) zostanie zastąpiony, gdy z niej wyjdziesz; zapis gry zostaje.", &[&at])
                };
                let rows = [(tr("Zacznij od nowa").to_owned(), String::new()), (tr("Zostaw").to_owned(), String::new())];
                ("restart", Tone::Danger, tr("Zacząć od nowa?").to_owned(), lead_text, rows, tr("Zostaw"))
            }
            _ => {
                let save = saves.get(g.idx).cloned().unwrap_or_else(|| Save::new(SaveKind::Sram));
                let why = match save.kind {
                    SaveKind::Qr => tr("Gra nie wróci w to miejsce. "),
                    SaveKind::Sram => tr("Gra zacznie od nowa, jak z czystym kartridżem. "),
                    _ => "",
                };
                let gone = tr(if s.cloud.is_some() { "Zapis zniknie z karty i z chmury. Tego nie da się cofnąć." } else { "Zapis zniknie z karty. Tego nie da się cofnąć." });
                let lead_text = format!("{why}{gone}");
                let rows = [(tr("Usuń").to_owned(), String::new()), (tr("Zostaw").to_owned(), String::new())];
                ("trash", Tone::Danger, trf("Usunąć {0}?", &[&save.name()]), lead_text, rows, tr("Zostaw"))
            }
        };
        ic(t, icon, tone, true, css());
        t.el("", css(), |t| {
            t.text("h-m", h_m(), &title);
            t.text("lead", lead().mt(S3), &lead_text);
            let list: Vec<(&str, &str, Option<(&str, Tone)>)> = rows.iter().map(|(a, b)| (a.as_str(), b.as_str(), None)).collect();
            opts_on(t, css().mt(S6), &list, s.focus, BG);
            let hints = css().rigid().flex().center().gap(S7).h(H_L).mt(S5).fs(T_XS).color(TEXT_2);
            t.el("hints modal-hints", hints, |t| {
                hint(t, &[Btn::A], "Wybierz");
                hint(t, &[Btn::B], close);
            });
        });
    });
}

/// The buttons of a modal of the saves (modalPick): up and down between the
/// two, A picks, B closes.
pub fn modal_input(s: &mut State, a: Action) -> bool {
    let Some(which) = s.modal else {
        return false;
    };
    let Some(g) = s.game else {
        s.modal = None;
        return true;
    };
    match a {
        Action::Up | Action::Down => s.focus = usize::from(a == Action::Down),
        Action::Back => {
            s.modal = None;
            if which == Modal::SaveConflict {
                // The console's own asks again when the game's page opens.
                let sub = if s.conflict.is_empty() { tr("Konsola zapyta przy następnym uruchomieniu gry") } else { tr("Konsola zapyta znowu na stronie gry") };
                s.conflict.clear();
                s.toast(Art::Icon("cloud"), tr("Wybór odłożony"), sub, Notice::Plain);
            }
        }
        Action::Accept => {
            s.modal = None;
            let pick = s.focus;
            let (sys, title) = (g.sys, g.title);
            match which {
                // The console's own: sold settles them, its answer tells (network::heard).
                Modal::SaveConflict if !s.conflict.is_empty() => {
                    let paths = std::mem::take(&mut s.conflict);
                    s.net_asks.push(crate::model::NetAsk::Resolve { paths, keep_local: pick == 1 });
                }
                Modal::SaveConflict => {
                    let list = s.saves_of(sys, title);
                    let here = list.iter().find(|x| x.kind == SaveKind::Qr).map_or("3 h 12 min".to_owned(), |x| x.at.clone());
                    if pick == 0
                        && let Some(qr) = list.iter_mut().find(|x| x.kind == SaveKind::Qr)
                    {
                        qr.at = "4 h 20 min".into();
                    }
                    let (at, from) =
                        if pick == 0 { (here, tr("z tej konsoli").to_owned()) } else { ("4 h 20 min".to_owned(), trf("z konsoli {0}", &[tr(OTHER_SOL)])) };
                    list.push(Save { at, seed: 13, from, ..Save::new(SaveKind::Copy) });
                    let kept = if pick == 0 { tr("Zostaje zapis z chmury") } else { tr("Zostaje zapis z tej konsoli") };
                    s.toast(Art::Icon("cloud"), kept, tr("Drugi jest kopią w zapisach gry"), Notice::Plain);
                }
                // From the title screen: no Quick Resume, no state, the cartridge's save kept.
                Modal::GameFresh if pick == 0 => crate::screens::launch(s, sys, title, false, 0, 1200),
                Modal::SaveDelete if pick == 0 => {
                    let list = s.saves_of(sys, title);
                    if g.idx < list.len() {
                        let gone = list.remove(g.idx);
                        let left = list.len();
                        // A save on the card goes from it, with its frame.
                        if let Some(file) = &gone.file {
                            for path in [file.clone(), format!("{file}.ppm")] {
                                if let Err(e) = std::fs::remove_file(&path)
                                    && e.kind() != std::io::ErrorKind::NotFound
                                {
                                    eprintln!("solui: {path}: {e}");
                                }
                            }
                        }
                        if let Some(view) = s.game.as_mut() {
                            view.idx = view.idx.min(left.saturating_sub(1));
                        }
                        let mut name = gone.name();
                        name.replace_range(..1, &name[..1].to_uppercase());
                        s.toast(Art::Icon("trash"), tr("Usunięto"), &format!("{name} · {title}"), Notice::Plain);
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
    true
}

/// Plays the game as its Start card would: from RAM, from the card, or new.
fn play(s: &mut State, g: &GameView) {
    let rec = model::recent().iter().find(|r| r.sys == g.sys && r.title == g.title);
    match rec.filter(|_| resumes(s, g)) {
        Some(r) if r.ram && s.in_ram => {
            s.toast(Art::Game(g.sys, g.title), &trf("Wznawiam: {0}", &[g.title]), tr("Z pamięci, od razu"), Notice::Plain);
        }
        Some(r) => crate::screens::launch(s, g.sys, g.title, true, r.seed, r.ms),
        None => crate::screens::launch(s, g.sys, g.title, false, 0, 1200),
    }
}

/// The page's buttons (gameInput); true when the press did something.
pub fn input(s: &mut State, a: Action) -> bool {
    let Some(mut g) = s.game else {
        return false;
    };
    let dir = matches!(a, Action::Left | Action::Right | Action::Up | Action::Down);
    match a {
        Action::PrevTab | Action::NextTab => {
            g.tab = if a == Action::PrevTab { g.tab.saturating_sub(1) } else { (g.tab + 1).min(shown_tabs(s, g.sys).len() - 1) };
            g.idx = 0;
            s.game = Some(g);
            return true;
        }
        Action::Back => {
            go(s, g.back);
            return true;
        }
        _ => {}
    }
    match g.tab {
        0 => match a {
            Action::Accept => play(s, &g),
            Action::X => {
                let key = (g.sys, g.title);
                let now = if let Some(at) = s.favs.iter().position(|f| *f == key) {
                    s.favs.remove(at);
                    false
                } else {
                    s.favs.push(key);
                    true
                };
                let title = tr(if now { tr("Dodano do Galerii Sław") } else { tr("Usunięto z Galerii Sław") });
                s.toast(Art::Icon("star"), title, g.title, Notice::Plain);
            }
            Action::Y if model::system_by_id(g.sys).tables => crate::screens::matching::open(s),
            Action::Menu if resumes(s, &g) => (s.modal, s.focus) = (Some(Modal::GameFresh), 1),
            _ => return dir,
        },
        1 => {
            let n = s.saves(g.sys, g.title).len();
            match a {
                Action::Up | Action::Down => {
                    g.idx = if a == Action::Up { g.idx.saturating_sub(1) } else { (g.idx + 1).min(n.saturating_sub(1)) };
                    s.game = Some(g);
                }
                _ if n == 0 => return dir,
                Action::Accept => {
                    let save = s.saves(g.sys, g.title)[g.idx].clone();
                    if s.ra_hardcore() && !s.ra_no_set && save.kind != SaveKind::Sram {
                        s.toast(Art::Icon("trophy"), tr("Tryb hardcore"), tr("Stany są wyłączone w grach z osiągnięciami"), Notice::Accent);
                    } else {
                        match save.kind {
                            SaveKind::Qr => play(s, &g),
                            SaveKind::Sram => crate::screens::launch(s, g.sys, g.title, false, 0, 1200),
                            SaveKind::State(n) => {
                                crate::screens::launch(s, g.sys, g.title, true, save.seed, 900);
                                if let Some(l) = s.launch.as_mut() {
                                    l.state = Some(n);
                                }
                            }
                            SaveKind::Copy => crate::screens::launch(s, g.sys, g.title, true, save.seed, 900),
                        }
                    }
                }
                Action::Y => {
                    s.modal = Some(Modal::SaveDelete);
                    s.focus = 1;
                }
                _ => return dir,
            }
        }
        _ => {
            if s.ra.is_none() {
                if a == Action::Accept {
                    s.ra_from_game = true;
                    go(s, Screen::RaLogin);
                }
                return true;
            }
            if s.ra_no_set || (live(s) && !s.ra_sets.contains_key(&(g.sys, g.title))) {
                return dir;
            }
            let n = s.ra_set(g.sys, g.title).len();
            let i = g.idx;
            let per_row = badge_cols(s);
            match a {
                Action::Left if i % per_row > 0 => g.idx -= 1,
                Action::Right if i % per_row < per_row - 1 && i + 1 < n => g.idx += 1,
                Action::Up if i >= per_row => g.idx -= per_row,
                Action::Down if i + per_row < n => g.idx += per_row,
                _ => return dir || a == Action::Accept,
            }
            s.game = Some(g);
        }
    }
    true
}

/// Unlocking an achievement in a game (EVENTS["ra-unlock"]): on the game's
/// page in that game, elsewhere in the last one played.
pub fn ra_unlock(s: &mut State) -> bool {
    if s.ra.is_none() {
        return false;
    }
    let (sys, title) = match s.game.filter(|_| s.screen == Screen::Game) {
        Some(g) if s.ra_no_set => {
            let _ = g;
            return false;
        }
        Some(g) => (g.sys, g.title),
        None => ("snes", "Super Mario World"),
    };
    let set = s.ra_sets.entry((sys, title)).or_insert_with(|| model::ra_set_at_first(sys, title));
    let Some(next) = set.iter_mut().find(|(_, on)| !*on) else {
        return false;
    };
    next.1 = true;
    let ((name, _, p), _) = *next;
    s.ra_queue += 1;
    if s.values[6][2] == 1 {
        s.toast(Art::Icon("trophy"), &trf("Osiągnięcie: {0}", &[name]), &trf("{0} pkt · {1}", &[&p.to_string(), title]), Notice::Plain);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::App;
    use std::path::Path;

    /// Y on Start's Quick Resume card asks as its page does, Zostaw in focus; asked yes, the game
    /// loads from its title screen. A card with no Quick Resume takes no Y.
    #[test]
    fn y_starts_a_quick_resume_over_from_its_card() {
        let mut app = App::new(Path::new("/nonexistent"), State::daily());
        assert!(app.input(Action::Y));
        let s = &app.state;
        assert_eq!((s.modal, s.focus, s.screen), (Some(Modal::GameFresh), 1, Screen::Home));
        assert_eq!(s.game.map(|g| (g.sys, g.title)), Some(("snes", "Super Mario World")));
        app.input(Action::Accept);
        assert_eq!((app.state.modal, app.state.screen), (None, Screen::Home), "Zostaw keeps the Quick Resume");
        app.input(Action::Y);
        app.input(Action::Up);
        app.input(Action::Accept);
        assert_eq!(app.state.screen, Screen::Launch, "from the title screen");

        let mut app = App::new(Path::new("/nonexistent"), State::daily());
        let recent = model::recent().iter().position(|r| !r.qr).expect("a game played with no Quick Resume");
        app.state.home_idx = recent;
        assert!(!app.input(Action::Y) && app.state.modal.is_none());
    }
}
