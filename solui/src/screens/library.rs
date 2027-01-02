//! Biblioteka (libraryHtml and libraryInput in makieta.js): first the
//! consoles, each with its epic name over its art, then an entry's games, a
//! grid of covers with the focused game's details beside it. LB and RB step
//! through the entries, LT and RT through the letters, X stars a game.
//! Kronika gracza (play time, as spruceOS's activity tracker has it) lists
//! the games played, the most first, in a period LT and RT step through.

use crate::batch::Rgba;
use crate::input::Action;
use crate::model::{self, Art, Entry, LibGame, Period, State, entries_of, gier, letter_of, played, tr, trf};
use crate::model::Tone as Notice;
use crate::screens::common::*;
use crate::screens::go;
use crate::ui::*;

/// From one small console card to the next: a card and the .track gap.
const CON_PITCH: f32 = 368.0;
/// Covers in a row of the grid.
const COLS: usize = 5;
/// On the handheld, four of them, at the width that has two rows of the tallest covers above its hints,
/// the focused one grown.
const COLS_HANDHELD: usize = 4;
const TILE_W: f32 = 216.0;
const TILE_W_HANDHELD: f32 = 188.0;
/// A title longer than this takes the smaller heading on the handheld: the side stays above its hints.
const LONG_TITLE: usize = 26;
/// The grid's height under the letter bar (.gb-clip less its top room).
const GRID_H: f32 = 712.0;
const TILE_GAP: f32 = 24.0;

fn columns(s: &State) -> usize {
    if s.handheld { COLS_HANDHELD } else { COLS }
}

pub fn build(t: &mut Tree, s: &State) {
    if s.empty {
        return empty(t, s);
    }
    let entries = entries_of(s.history);
    let e = &entries[s.lib_sys.min(entries.len() - 1)];
    if s.lib_games {
        games(t, s, &entries, e);
    } else {
        consoles(t, s, &entries, e);
    }
}

/// Kronika gracza's games in its period, the most played first, and each
/// one's seconds in it.
fn played_games(s: &State) -> Vec<(LibGame, u64)> {
    let game = |(sys, title, secs): (&'static str, &'static str, u64)| Some((LibGame { sys, title, game: model::game(sys, title)? }, secs));
    model::time_in(s.lib_period).into_iter().filter_map(game).collect()
}

/// An entry's games, and the one in focus.
fn focused(s: &State, e: &Entry) -> (Vec<LibGame>, usize) {
    let games = match () {
        _ if s.bare.as_deref() == Some(e.id) => Vec::new(),
        _ if e.id == "time" => played_games(s).into_iter().map(|(g, _)| g).collect(),
        _ => model::games_of_entry(e.id, &s.favs),
    };
    let gi = s.lib_game.get(e.id).copied().unwrap_or(0).min(games.len().saturating_sub(1));
    (games, gi)
}

/// The games' top bar: the brand, where it is, the entries either side
/// between the bumpers, the status pill.
fn games_bar(t: &mut Tree, s: &State, entries: &[Entry], e: &Entry) {
    let bar = css().abs().left(SAFE_X).right(SAFE_X).top(SAFE_Y).h(H_L).flex().center().gap(S7);
    t.el("topbar", bar, |t| {
        brand(t);
        t.text("crumb", css().fs(T_S).color(TEXT_2), tr("Biblioteka"));
        let nav = css().flex().center().gap(S4).h(H_L).pad(0.0, S2).r(R_PILL).bg(VEIL).fs(T_XS).fw(600.0).color(TEXT_3);
        t.el("sysnav", nav, |t| {
            let bumper = |b: Btn| Css { bg: None, ..g_css(b).color(TEXT_3) };
            let label = |x: Option<&Entry>| x.map_or("", |x| x.short.unwrap_or(tr(x.name)));
            btn_as(t, Btn::Lb, bumper(Btn::Lb));
            t.text("", css(), label(s.lib_sys.checked_sub(1).map(|i| &entries[i])));
            let current = css().grid().place_center().h(H_S).pad(0.0, S5).r(R_PILL).bg(VEIL_ON).fs(T_S).fw(700.0).color(TEXT);
            t.text("", current, tr(e.epic));
            t.text("", css(), label(entries.get(s.lib_sys + 1)));
            btn_as(t, Btn::Rb, bumper(Btn::Rb));
        });
        status(t, s, css().ml_auto());
    });
}

/// An entry with no games: a console with none on the card yet (most, at
/// first), or no favourites. LB and RB still step on.
fn bare(t: &mut Tree, s: &State, entries: &[Entry], e: &Entry) {
    t.el("sect", css().fill().clip().bg(BG), |t| {
        t.wave(Rgba::hex(0x071a1e).mix(Rgba::hex(e.hue), 0.46));
        games_bar(t, s, entries, e);
        let cols = vec![taffy::prelude::length(760.0), taffy::prelude::minmax(taffy::prelude::length(0.0), taffy::prelude::fr(1.0))];
        t.el("lib-main", css().abs().left(SAFE_X).right(SAFE_X).top(TOP).bottom(BOTTOM).grid().cols(cols).gap(S9), |t| {
            let note = css().align_self(AlignSelf::START).pad(S6, S6).r(R_PANEL).bg(SURFACE).fs(T_S).color(TEXT_2);
            let text = match crate::games::folder(e.id) {
                _ if e.id == "time" => tr("W tym okresie nic nie grano. LT i RT zmieniają okres.").to_owned(),
                Some(dir) => trf("Nie ma jeszcze gier na tę konsolę. Wrzuć je do folderu {0} na dysku albo wgraj przez WebUI.", &[dir]),
                None => tr("Nie ma jeszcze ulubionych. X na grze w Bibliotece dodaje ją do Galerii Sław.").to_owned(),
            };
            t.text("empty-note", note, &text);
            t.leaf("", css());
        });
        hints_abs(t, |t| {
            if e.id == "time" {
                hint(t, &[Btn::Lt, Btn::Rt], "Okres");
            }
            hint(t, &[Btn::Lb, Btn::Rb], "Konsola");
            hint(t, &[Btn::B], "Wstecz");
        });
    });
}

/// The console rail's shift for the card in focus on a view so wide: it stays third until the rail's end, where
/// the last card stops at the right margin as the first starts at the left one, whole on the screen with room for
/// its focus. Fewer cards fit a handheld's view than the TV's.
fn rail_x(focus: usize, cards: usize, width: f32) -> f32 {
    let end = (cards as f32 * CON_PITCH - S6 + 2.0 * SAFE_X - width).max(0.0);
    -(focus.saturating_sub(2) as f32 * CON_PITCH).min(end)
}

fn consoles(t: &mut Tree, s: &State, entries: &[Entry], e: &Entry) {
    t.el("sect", css().fill().clip().bg(BG), |t| {
        t.wave(Rgba::hex(0x071a1e).mix(Rgba::hex(e.hue), 0.46));
        topbar(t, s);
        hero(t, s, e);
        t.el("con-rail", css().abs().left(0.0).right(0.0).bottom(BOTTOM), |t| {
            let head = css().flex().items(AlignItems::BASELINE).gap(S3).h(H_S).mb(S4).pad(0.0, SAFE_X).fs(T_S).fw(700.0);
            t.el("rail-head", head, |t| {
                t.anon(tr("Konsole"));
                t.text("rail-n", css().color(TEXT_3).fw(400.0), &model::shown_systems().len().to_string());
            });
            let x = rail_x(s.lib_sys, entries.len(), view().0);
            let track = css().flex().gap(S6).pad4(0.0, 0.0, 0.0, SAFE_X).translate(x, 0.0).motion(Motion::Track("sys".into()));
            t.el("track", track, |t| {
                for (i, x) in entries.iter().enumerate() {
                    let card = Con { id: x.id, name: x.name, epic: x.epic, hue: x.hue, games: model::games_of_entry(x.id, &s.favs).len() };
                    con_card(t, &card, x.system, &format!("s{i}"), i == s.lib_sys && !s.tabs_focus, true);
                }
            });
        });
        hints_abs(t, |t| {
            if s.tabs_focus {
                hint(t, &[Btn::Dpad], "Sekcja");
                hint(t, &[Btn::A], "Wejdź");
            } else {
                hint(t, &[Btn::A], "Przeglądaj gry");
                hint(t, &[Btn::B], "Start");
                hint(t, &[Btn::Lb, Btn::Rb], "Sekcje");
            }
        });
    });
}

/// The hints along the bottom of a section.
fn hints_abs(t: &mut Tree, f: impl FnOnce(&mut Tree)) {
    let hints = css().abs().left(SAFE_X).right(SAFE_X).bottom(SAFE_Y).rigid().flex().center().gap(S7).h(H_L);
    t.el("hints hints-abs", hints.fs(T_XS).color(TEXT_2), f);
}

/// The console in focus, large (conHero): its epic name and tagline beside
/// its render, what is on the card, and what to know before playing.
fn hero(t: &mut Tree, s: &State, e: &Entry) {
    t.el("con-hero", css().abs().left(SAFE_X).right(SAFE_X).top(TOP).h(400.0), |t| {
        // Every game: the consoles' logos (logoWall); play time: the covers of the games played
        // most (coverWall); a console: its render.
        if e.id == "all" {
            let size = if s.handheld { (560.0, 300.0) } else { (720.0, 400.0) };
            logo_wall(t, css().abs().right(0.0).top(0.0), size, (S6, S5));
        } else if e.id == "time" {
            let (w, h, tile) = if s.handheld { (560.0, 300.0, 120.0) } else { (720.0, 400.0, 162.0) };
            cover_wall(t, css().abs().right(0.0).top(0.0).w(w).h(h), tile, S5);
        } else {
            let art = Picture { path: format!("platforms/{}.webp", e.id), fit: Fit::Fill, shrink: Some((860, 573)) };
            let style = if s.handheld { css().abs().right(0.0).top(-S4).w(560.0) }
                else { css().abs().right(-40.0).top(-80.0).w(860.0) };
            t.picture("con-hero-img", style.aspect(1.5), art);
        }
        let width = if s.handheld { 760.0 } else { 1000.0 };
        let text = || css().rel().max_w(width);
        // A console's logo stands for its name above the epic one.
        let (logo_w, logo_h) = if s.handheld { (150.0, 56.0) } else { (192.0, 72.0) };
        match e.system {
            Some(sys) => logo(t, "hero-logo", text(), sys.id, logo_w, logo_h),
            None => t.text("eyebrow", text().fs(T_XS).fw(700.0).color(TEXT_2), tr(e.name)),
        }
        let title = if s.handheld { h_l() } else { h_xl() };
        t.text("h-xl", merge(title, text().mt(S2)), tr(e.epic));
        let why = match e.system {
            Some(sys) if sys.id == "nds" => {
                Some(tr("Poruszaj rysikiem gałkami lub przytrzymaj LT i użyj krzyżaka. Naciśnij RT, aby dotknąć ekranu."))
            }
            Some(sys) if sys.id == "n3ds" => Some(tr("Przytrzymaj LT i użyj krzyżaka, aby poruszać rysikiem. RT dotyka dolnego ekranu.")),
            Some(sys) if sys.id == "ps2" => Some(tr("Obsługa PS2 jest eksperymentalna. Gry mogą zwalniać lub się nie uruchomić.")),
            Some(sys) if sys.id == "xbox" => Some(tr("Obsługa Xbox jest eksperymentalna. Gry mogą zwalniać lub się nie uruchomić.")),
            Some(sys) if sys.id == "psp" => {
                Some(tr("Obsługa PSP jest eksperymentalna. Niektóre gry mogą zwalniać lub się nie uruchomić."))
            }
            Some(sys) if sys.id == "gamecube" => {
                Some(tr("Obsługa GameCube jest eksperymentalna. Szybkość zależy od gry i urządzenia. Niektóre gry mogą działać wolno lub się nie uruchomić."))
            }
            Some(sys) if sys.id == "dc" => {
                Some(tr("Obsługa Dreamcasta jest eksperymentalna. Gry mogą zwalniać lub się nie uruchomić."))
            }
            Some(sys) if sys.id == "n64" && !s.handheld => {
                Some(tr("Ta konsola uciągnie tylko część gier N64. Gry, które zwalniają, mają oznaczenie w przeglądarce gier."))
            }
            _ => None,
        };
        // On the handheld the warning takes the tagline's place.
        if let Some(why) = why.filter(|_| s.handheld) {
            t.text("lead", text().mt(S2).fs(T_XS).color(TEXT_2), why);
        } else {
            t.text("lead", lead().rel().max_w(width), tr(e.tagline));
        }
        let last = model::recent().iter().find(|h| Some(h.sys) == e.system.map(|x| x.id)).filter(|_| s.history);
        let count = gier(model::games_of_entry(e.id, &s.favs).len());
        let total: u64 = model::time_in(Period::All).iter().map(|p| p.2).sum();
        let meta = match last {
            _ if e.id == "time" => trf("{0} · razem {1}", &[&count, &played(total)]),
            Some(h) => trf("{0} · ostatnio {1}", &[&count, h.title]),
            None => count,
        };
        t.text("hero-meta", text().ellipsis().mt(if s.handheld { S2 } else { S4 }).fs(T_S).color(TEXT_2), &meta);
        if let Some(why) = why.filter(|_| !s.handheld) {
            tip(t, "tip", "info", Tone::None, &[(why, None)], css().mt(S6).rel().max_w(1000.0));
        }
    });
}

fn games(t: &mut Tree, s: &State, entries: &[Entry], e: &Entry) {
    let (list, gi) = focused(s, e);
    let Some(game) = list.get(gi).copied() else {
        return bare(t, s, entries, e);
    };
    let sys = model::system_by_id(game.sys);
    // Kronika gracza: each game's time in the period, and the period between LT and RT.
    let time = e.id == "time";
    let spent: Vec<u64> = if time { played_games(s).iter().map(|g| g.1).collect() } else { Vec::new() };
    t.el("sect", css().fill().clip().bg(BG), |t| {
        t.wave(Rgba::hex(0x071a1e).mix(Rgba::hex(sys.hue), 0.46));
        games_bar(t, s, entries, e);
        let cols = vec![taffy::prelude::length(488.0), taffy::prelude::minmax(taffy::prelude::length(0.0), taffy::prelude::fr(1.0))];
        t.el("gb", css().abs().left(SAFE_X).right(SAFE_X).top(TOP).bottom(BOTTOM).grid().cols(cols).gap(S8), |t| {
            side(t, s, game, spent.get(gi).map(|&secs| (s.lib_period, secs)));
            t.el("gb-main", css().col().min_h(0.0), |t| {
                let head = css().rigid().flex().center().justify(JustifyContent::SPACE_BETWEEN).h(H_M).mb(S3);
                t.el("list-head", head.fs(T_XS).color(TEXT_2), |t| {
                    // The handheld's says only what the tabs and the period's bar beside it do not.
                    if time {
                        let total = played(spent.iter().sum());
                        let line = format!("{total} · {}", gier(list.len()));
                        let line = if s.handheld { line } else { format!("{} · {line}", tr(s.lib_period.label())) };
                        t.text("", css(), &line);
                        periods(t, s.lib_period);
                    } else {
                        let line = if s.handheld { gier(list.len()) } else { format!("{} · {}", tr(e.name), gier(list.len())) };
                        t.text("", css(), &line);
                        letters(t, &list, gi);
                    }
                });
                grid(t, s, e, &list, gi, &spent);
            });
        });
        hints_abs(t, |t| {
            // The handheld's buttons in the side say these two.
            if !s.handheld {
                hint(t, &[Btn::A], "Graj");
            }
            if crate::screens::game::resumes_game(s, game.sys, game.title) {
                hint(t, &[Btn::Y], "Od nowa");
            }
            hint(t, &[Btn::X], "Ulubiona");
            if !s.handheld {
                hint(t, &[Btn::Menu], "Szczegóły");
            }
            hint(t, &[Btn::Lt, Btn::Rt], if time { "Okres" } else { "Litera" });
            hint(t, &[Btn::Lb, Btn::Rb], "Konsola");
            hint(t, &[Btn::B], "Wstecz");
        });
    });
}

/// The letter bar: the focused game's letter between its neighbours.
fn letters(t: &mut Tree, list: &[LibGame], gi: usize) {
    let mut letters: Vec<String> = Vec::new();
    for g in list {
        let l = letter_of(g.title);
        if !letters.contains(&l) {
            letters.push(l);
        }
    }
    let li = letters.iter().position(|l| *l == letter_of(list[gi].title)).unwrap_or(0);
    let bar = css().flex().center().gap(S3).h(H_M).pad(0.0, S2).r(R_PILL).bg(VEIL);
    t.el("letters", bar, |t| {
        // .letters span: the glyphs are spans too, centred as the letters.
        let bumper = |b: Btn| Css { bg: None, ..g_css(b).color(TEXT_3).text_center() };
        let side = css().min_w(32.0).text_center().color(TEXT_3);
        btn_as(t, Btn::Lt, bumper(Btn::Lt));
        t.text("", side.clone(), li.checked_sub(1).map_or("", |i| letters[i].as_str()));
        let current = css().grid().place_center().min_w(H_XS).h(H_XS).r(R_PILL).bg(VEIL_ON).fs(T_S).color(TEXT);
        t.text("", current, &letters[li]);
        t.text("", side, letters.get(li + 1).map_or("", |l| l.as_str()));
        btn_as(t, Btn::Rt, bumper(Btn::Rt));
    });
}

/// The periods of play time between LT and RT (as the letters' bar): the
/// one shown between those either side, in words.
fn periods(t: &mut Tree, now: Period) {
    let all = model::periods();
    let at = all.iter().position(|&p| p == now).unwrap_or(all.len() - 1);
    let bar = css().flex().center().gap(S3).h(H_M).pad(0.0, S2).r(R_PILL).bg(VEIL);
    t.el("letters periods", bar, |t| {
        let bumper = |b: Btn| Css { bg: None, ..g_css(b).color(TEXT_3).text_center() };
        let side = css().text_center().color(TEXT_3);
        btn_as(t, Btn::Lt, bumper(Btn::Lt));
        t.text("", side.clone(), at.checked_sub(1).map_or("", |i| tr(all[i].short())));
        // A <b> in the mockup: bold.
        let current = css().grid().place_center().min_w(H_XS).h(H_XS).pad(0.0, S4).r(R_PILL).bg(VEIL_ON).fs(T_S).fw(700.0).color(TEXT);
        t.text("", current, tr(all[at].short()));
        t.text("", side, all.get(at + 1).map_or("", |p| tr(p.short())));
        btn_as(t, Btn::Rt, bumper(Btn::Rt));
    });
}

/// The games played most as a row of their covers (coverWall), Kronika
/// gracza's art: each cw wide and a third taller, gap apart.
pub(crate) fn cover_wall(t: &mut Tree, style: Css, cw: f32, gap: f32) {
    let top = model::time_in(Period::All);
    t.el("cover-wall", style.flex().center().justify(JustifyContent::CENTER).gap(gap), |t| {
        for &(sys, title, _) in top.iter().take(4) {
            let Some(game) = model::game(sys, title) else { continue };
            t.el("cw", css().rel().rigid().w(cw).h(cw * 4.0 / 3.0).r(R_CONTROL).clip(), |t| {
                cover(t, &LibGame { sys, title, game }, None, true, 0);
            });
        }
    });
}

/// The focused game's details (gameSide): its console, title, metadata, how
/// it was played, what to know, and its two actions; in Kronika gracza, its
/// time in the period shown.
fn side(t: &mut Tree, s: &State, game: LibGame, spent: Option<(Period, u64)>) {
    let sys = model::system_by_id(game.sys);
    let played_now = model::recent().iter().find(|h| h.sys == game.sys && h.title == game.title);
    let qr = played_now.is_some_and(|h| h.qr);
    let fav = s.favs.contains(&(game.sys, game.title));
    let slow = model::slow_game(s.handheld, game.sys, game.title);
    let column = css().col().items(AlignItems::FLEX_START).pad4(H_M + S3 + S4, 0.0, 0.0, 0.0);
    t.el("gb-side", column, |t| {
        // The handheld's small screen says what is not on the cover: its title, a line about it and
        // the time played. Its badges say the rest, the game's page all of it.
        if s.handheld {
            let title = if game.title.chars().count() > LONG_TITLE { h_m() } else { h_l() };
            t.text("h-l", title, game.title);
            t.text("game-meta", css().mt(S4).align_self(AlignSelf::STRETCH).ellipsis().fs(T_XS).color(TEXT_2), &line(sys, game.game));
        } else {
            t.text("eyebrow", css().fs(T_XS).fw(700.0).color(TEXT_2), &format!("{} · {}", sys.name, tr(sys.epic)));
            t.text("h-l", h_l().mt(S2), game.title);
            let meta = model::game_meta(game.game);
            let meta_css = css().mt(S4).fs(T_XS).color(TEXT_2);
            t.text("game-meta", if meta.is_empty() { meta_css.none() } else { meta_css }, &meta);
        }
        // Every game played, not only Start's (recent): the game host's own count.
        let total = model::time_of(game.sys, game.title).filter(|_| s.history).map(played);
        let was_played = total.is_some();
        let how = match (total, spent) {
            (Some(total), Some((p, secs))) if p != Period::All => trf("{0}: {1} · razem {2}", &[tr(p.short()), &played(secs), &total]),
            (Some(total), _) => trf("Grano {0}", &[&total]),
            (None, _) => tr("Jeszcze nie grana").to_owned(),
        };
        // Kronika gracza says the time; its tile's star says the rest.
        if s.handheld {
            if was_played {
                t.text("hero-meta", css().mt(S2).fs(T_XS).color(TEXT_2), &how);
            }
        } else {
            let how = if fav && spent.is_none() { format!("{how}{}", tr(" · w Galerii Sław")) } else { how };
            t.text("hero-meta", css().mt(S4).fs(T_S).color(TEXT_2), &how);
        }
        let states: Vec<(&str, Tone, &str)> = [
            (qr && s.history && !s.handheld).then_some((tr("Quick Resume: zawieszona"), Tone::None, "pause")),
            slow.map(|why| (why, Tone::Accent, "warn")),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !states.is_empty() {
            t.el("states", css().flex().wrap().gap(S3).mt(S5), |t| {
                for (label, tone, icon) in states {
                    pill(t, label, tone, Some(icon), false, "");
                }
            });
        }
        let row = css().flex().gap(S3).mt(S7).align_self(AlignSelf::STRETCH);
        t.el("cta-row", row, |t| {
            let cta = css().grow_auto().flex().center().justify(JustifyContent::CENTER).gap(S3).h(H_L).pad4(0.0, S6, 0.0, S3);
            let cta = cta.r(R_PILL).fs(T_S).fw(700.0).nowrap();
            t.el("cta", cta.bg(TEXT).color(ON_TONE), |t| {
                btn_as(t, Btn::A, g_css(Btn::A).bg(ON_TONE).color(TEXT));
                t.text("", css(), tr("Graj"));
            });
            let more = css().rigid().flex().center().justify(JustifyContent::CENTER).gap(S3).h(H_L).pad4(0.0, S5, 0.0, S3);
            t.el("cta-2", more.r(R_PILL).bg(VEIL_ON).fs(T_S).fw(600.0).nowrap().color(TEXT), |t| {
                btn_as(t, Btn::Menu, g_css(Btn::Menu));
                t.text("", css(), tr("Szczegóły"));
            });
        });
    });
}

/// A game in a line for the handheld: its console, year and genre.
fn line(sys: &model::System, g: &crate::fixture::Game) -> String {
    let year = if g.year > 0 { g.year.to_string() } else { String::new() };
    [sys.name, year.as_str(), tr(g.genre)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
}

/// The grid of covers, scrolled to keep the focused row second; only the
/// rows near the view load their box art.
fn grid(t: &mut Tree, s: &State, e: &Entry, list: &[LibGame], gi: usize, spent: &[u64]) {
    // Mixed lists (all games, favourites) keep portrait tiles and fit each box inside.
    let tw = if s.handheld { TILE_W_HANDHELD } else { TILE_W };
    let th = e.system.map_or(288.0, |sys| sys.tile) * tw / TILE_W;
    let pitch = th + TILE_GAP;
    let cols = columns(s);
    let height = if s.handheld { view().1 - TOP - BOTTOM - H_M - S3 - S4 } else { GRID_H };
    let rows = list.len().div_ceil(cols);
    let visible = (((height + TILE_GAP) / pitch).floor() as usize).max(1);
    let keep = visible.saturating_sub(1).min(1);
    let row_off = (gi / cols).saturating_sub(keep).min(rows.saturating_sub(visible));
    let clip = css().grow(1.0).min_h(0.0).mx(-S4).pad(0.0, S4).clip();
    // The handheld's last row ends at the grid's end: room for the focus' outline.
    let clip = if s.handheld { clip.mb(-S4) } else { clip };
    t.el("gb-clip", clip, |t| {
        let tracks = vec![taffy::prelude::length(tw); cols];
        let grid = css().grid().cols(tracks).gap(S5).pad4(S4, 0.0, 0.0, 0.0).translate(0.0, -(row_off as f32) * pitch);
        t.el("gb-grid", grid.motion(Motion::Track(format!("g-{}", e.id))), |t| {
            for (i, g) in list.iter().enumerate() {
                let near = (row_off.saturating_sub(1)..=row_off + visible + 1).contains(&(i / cols));
                let chip = match spent.get(i) {
                    Some(&secs) => Some(Chip::Time(model::played_short(secs))),
                    None => e.system.is_none().then_some(Chip::Console),
                };
                tile(t, s, e, g, i, i == gi, th, near, chip.as_ref());
            }
        });
    });
}

/// The chip under a cover: its console's mark in mixed lists, its time in Kronika gracza.
enum Chip {
    Console,
    Time(String),
}

/// A grid tile (tileHtml): the cover, and badges for a suspended game, a
/// favourite, a warning.
#[allow(clippy::too_many_arguments)]
fn tile(t: &mut Tree, s: &State, e: &Entry, g: &LibGame, i: usize, focus: bool, th: f32, load: bool, chip: Option<&Chip>) {
    let mut gt = css().rel().h(th).r(R_CONTROL).motion(Motion::Grow(format!("g{}{i}", e.id)));
    if focus {
        gt = gt.outline(4.0, 4.0, FOCUS).scale(1.05).z(1);
    }
    let qr = model::recent().iter().any(|h| h.qr && h.sys == g.sys && h.title == g.title) && s.history;
    let fav = s.favs.contains(&(g.sys, g.title));
    let warn = model::slow_game(s.handheld, g.sys, g.title).is_some();
    let badges = [qr, fav, warn].into_iter().filter(|&on| on).count();
    t.el(if focus { "gt is-focus" } else { "gt" }, gt, |t| {
        cover(t, g, chip, load, badges);
        if qr || fav || warn {
            t.el("gt-badges", css().abs().right(S3).bottom(S3).flex().gap(S2), |t| {
                for (on, icon, accent) in [(qr, "pause", false), (fav, "star", false), (warn, "warn", true)] {
                    if on {
                        let badge = css().grid().place_center().size(H_XS, H_XS).r(R_PILL).bg(if accent { ACCENT } else { TEXT });
                        let class = if accent { "tone-accent" } else { "" };
                        t.el(class, badge.color(ON_TONE), |t| t.icon("", css(), icon, I_S));
                    }
                }
            });
        }
    });
}

/// A grid cover (cover() at its small size): box art, whole, on the
/// surface, the console's chip under it in mixed lists; the drawn cover's
/// text under the art, hidden. Beside two badges or more the console's mark
/// is at most 72 wide, so its chip ends before them.
fn cover(t: &mut Tree, g: &LibGame, chip: Option<&Chip>, load: bool, badges: usize) {
    let system = model::system_by_id(g.sys);
    let look = hash(g.title) % 3;
    // A game read from the card has no box art yet: its drawn cover shows.
    let drawn = g.game.img.is_empty();
    let class = format!("cover cv-{look}{}", if drawn { "" } else { " is-real" });
    let real = css().fill().col().justify(JustifyContent::SPACE_BETWEEN).gap(S2).clip().r(R_CONTROL).color(WHITE);
    let hue = Rgba::hex(system.hue);
    let real = if drawn { real.pad(S4, S4).gradient(160.0, hue, hue.mix(BLACK, 0.7)) } else { real.bg(SURFACE) };
    t.el(&class, real, |t| {
        let sys = css().rel().fs(T_XS).fw(800.0).ls(0.08).color(COVER_SYS);
        let name = css().rel().fs(T_S).fw(800.0).lh(1.04).ls(-0.01);
        let (sys, name) = if drawn { (sys, name) } else { (sys.hidden(), name.hidden()) };
        // A drawn cover says its chip where the console's mark is: Kronika gracza's time.
        let time = match chip {
            Some(Chip::Time(time)) => Some(time.as_str()),
            _ => None,
        };
        if look == 1 {
            t.text("cover-title", name.fs(T_XS).ls(0.16).upper(), g.title);
            cover_sys(t, sys, g.sys, time);
        } else {
            cover_sys(t, sys, g.sys, time);
            t.text("cover-title", name, g.title);
        }
        if load && !drawn {
            let picture = Picture { path: model::boxart(g.game.img), fit: Fit::Contain, shrink: Some((216, 288)) };
            t.picture("", css().fill(), picture);
        }
        // With box art only, as the mockup's (its chip is part of the art).
        let place = chip_css().abs().left(S3).bottom(S3).pad(0.0, S3);
        match chip.filter(|_| !drawn) {
            Some(Chip::Console) => chip_mark(t, place, g.sys, if badges >= 2 { 72.0 } else { f32::INFINITY }),
            Some(Chip::Time(time)) => t.text("pill chip", place, time),
            None => {}
        }
    });
}

const WHITE: Rgba = Rgba::hex(0xffffff);
const COVER_SYS: Rgba = Rgba::hex(0xffffff).alpha(0xc8 as f32 / 255.0);

/// The mockup's hashOf: a cover's look comes from its title.
fn hash(text: &str) -> u32 {
    text.chars().fold(7u32, |h, c| h.wrapping_mul(31).wrapping_add(c as u32))
}

/// No games on the card: a note on where to add them.
fn empty(t: &mut Tree, s: &State) {
    t.el("sect", css().fill().clip().bg(BG), |t| {
        t.wave(Rgba::hex(0x071a1e).mix(Rgba::hex(0x1f6f7a), 0.46));
        topbar(t, s);
        let cols = vec![taffy::prelude::length(760.0), taffy::prelude::minmax(taffy::prelude::length(0.0), taffy::prelude::fr(1.0))];
        t.el("lib-main", css().abs().left(SAFE_X).right(SAFE_X).top(TOP).bottom(BOTTOM).grid().cols(cols).gap(S9), |t| {
            let note = css().align_self(AlignSelf::START).pad(S6, S6).r(R_PANEL).bg(SURFACE).fs(T_S).color(TEXT_2);
            t.text("empty-note", note, tr("Biblioteka jest pusta. Gry dodasz ze Startu albo w Ustawienia › Gry."));
            t.leaf("", css());
        });
        hints_abs(t, |t| {
            hint(t, &[Btn::B], "Start");
            hint(t, &[Btn::Lb, Btn::Rb], "Sekcje");
        });
    });
}

/// The library's buttons (libraryInput); true when the press did something.
pub fn input(s: &mut State, a: Action) -> bool {
    let entries = entries_of(s.history);
    if s.empty || !s.lib_games {
        match a {
            Action::Back => go(s, crate::model::Screen::Home),
            _ if s.empty => return !matches!(a, Action::Guide | Action::GuideHold),
            Action::Left => s.lib_sys = s.lib_sys.saturating_sub(1),
            Action::Right => s.lib_sys = (s.lib_sys + 1).min(entries.len() - 1),
            Action::Up => s.tabs_focus = true,
            Action::Accept => s.lib_games = true,
            Action::Down => {}
            _ => return false,
        }
        return true;
    }
    let e = &entries[s.lib_sys];
    // Kronika gracza: LT and RT step through the periods, not the letters.
    if e.id == "time" && matches!(a, Action::PrevPage | Action::NextPage) {
        let all = model::periods();
        let at = all.iter().position(|&p| p == s.lib_period).unwrap_or(all.len() - 1);
        let to = if a == Action::NextPage { (at + 1).min(all.len() - 1) } else { at.saturating_sub(1) };
        s.lib_period = all[to];
        s.lib_game.insert("time", 0);
        return true;
    }
    let (list, mut gi) = focused(s, e);
    if list.is_empty() {
        match a {
            Action::PrevTab => s.lib_sys = s.lib_sys.saturating_sub(1),
            Action::NextTab => s.lib_sys = (s.lib_sys + 1).min(entries.len() - 1),
            Action::Back => s.lib_games = false,
            _ => return !matches!(a, Action::Guide | Action::GuideHold),
        }
        return true;
    }
    let last = list.len().saturating_sub(1);
    let cols = columns(s);
    match a {
        Action::Left if gi % cols > 0 => gi -= 1,
        Action::Right if gi % cols < cols - 1 && gi < last => gi += 1,
        Action::Up if gi >= cols => gi -= cols,
        Action::Down if gi + cols <= last => gi += cols,
        Action::Down if gi / cols < last / cols => gi = last,
        Action::Left | Action::Right | Action::Up | Action::Down => {}
        Action::PrevPage | Action::NextPage => gi = letter_jump(&list, gi, a == Action::NextPage),
        Action::PrevTab => {
            s.lib_sys = s.lib_sys.saturating_sub(1);
            return true;
        }
        Action::NextTab => {
            s.lib_sys = (s.lib_sys + 1).min(entries.len() - 1);
            return true;
        }
        Action::Back => {
            s.lib_games = false;
            return true;
        }
        Action::Accept => {
            // A game left with Quick Resume comes back where it was.
            let (game_sys, title) = (list[gi].sys, list[gi].title);
            let left = model::recent().iter().find(|r| r.qr && r.sys == game_sys && r.title == title && s.history);
            crate::screens::launch(s, game_sys, title, left.is_some(), left.map_or(0, |r| r.seed), 1200);
            return true;
        }
        Action::X => {
            let key = (list[gi].sys, list[gi].title);
            let now = if let Some(at) = s.favs.iter().position(|f| *f == key) {
                s.favs.remove(at);
                false
            } else {
                s.favs.push(key);
                true
            };
            let title = tr(if now { "Dodano do Galerii Sław" } else { "Usunięto z Galerii Sław" });
            s.toast(Art::Icon("star"), title, list[gi].title, Notice::Plain);
        }
        Action::Menu => {
            crate::screens::game::open(s, list[gi].sys, list[gi].title, crate::model::Screen::Library);
            return true;
        }
        // From its title screen, asked first, as on its page.
        Action::Y if crate::screens::game::resumes_game(s, list[gi].sys, list[gi].title) => {
            crate::screens::game::start_over(s, list[gi].sys, list[gi].title);
            return true;
        }
        _ => return false,
    }
    s.lib_game.insert(e.id, gi);
    true
}

/// The first game of the next letter, or of this letter (then the one
/// before) going back (letterJump).
fn letter_jump(list: &[LibGame], gi: usize, forward: bool) -> usize {
    let cur = letter_of(list[gi].title);
    if forward {
        return (gi + 1..list.len()).find(|&k| letter_of(list[k].title) != cur).unwrap_or(gi);
    }
    let mut k = gi;
    while k > 0 && letter_of(list[k - 1].title) == cur {
        k -= 1;
    }
    if k < gi || k == 0 {
        return k;
    }
    let prev = letter_of(list[k - 1].title);
    while k > 0 && letter_of(list[k - 1].title) == prev {
        k -= 1;
    }
    k
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Four covers a row beside the side, and two rows of the tallest above the hints.
    #[test]
    fn a_handheld_grid_has_four_covers_in_two_whole_rows() {
        let (w, h) = (1600.0, 900.0);
        let beside = w - 2.0 * SAFE_X - 488.0 - S8;
        assert!(COLS_HANDHELD as f32 * TILE_W_HANDHELD + (COLS_HANDHELD - 1) as f32 * S5 <= beside);
        let tallest = 288.0 * TILE_W_HANDHELD / TILE_W;
        assert!(2.0 * tallest + TILE_GAP <= h - TOP - BOTTOM - H_M - S3 - S4);
    }

    /// The line says what it knows, in the shape of the others' dots.
    #[test]
    fn a_games_line_leaves_out_what_is_not_known() {
        let nes = model::system_by_id("nes");
        let game = |year, genre| crate::fixture::Game { year, genre, ..*model::game("nes", "Super Mario Bros. 3").unwrap() };
        assert_eq!(line(nes, &game(1990, "RPG")), "NES · 1990 · RPG");
        assert_eq!(line(nes, &game(0, "")), "NES");
    }

    /// However many cards, the last one ends at the right margin on the TV and on the handheld, and a short rail
    /// does not move.
    #[test]
    fn the_rails_last_card_stays_inside_the_margin() {
        for width in [1920.0, 1600.0] {
            for cards in 5..12 {
                let last = SAFE_X + (cards - 1) as f32 * CON_PITCH + rail_x(cards - 1, cards, width) + CON_PITCH - S6;
                assert_eq!(last, width - SAFE_X, "{cards} cards on {width}");
            }
            // The focus stays third while the rail can go on.
            assert_eq!(rail_x(4, 11, width), -2.0 * CON_PITCH);
        }
        assert_eq!(rail_x(3, 4, 1920.0), 0.0);
        assert_eq!(rail_x(3, 3, 1600.0), 0.0);
    }
}
