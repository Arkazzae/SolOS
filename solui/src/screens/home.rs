//! Start (homeHtml and homeInput in makieta.js): the headline column on the
//! left, and two rails of cards: games (Quick Resume, recently played, the
//! way into the library), and the consoles under them. A rail keeps its
//! focused card in the first slot until its end; down lifts the rows to the
//! consoles, up from the games goes to the tabs.

use crate::batch::Rgba;
use crate::input::Action;
use crate::model::{self, Art, Screen, State, System, gier, konsol, na_konsolach, tr, trf};
use crate::screens::go;
use crate::screens::common::*;
use crate::ui::*;

/// A drawn cover's text: white, the console's name a little faded.
const WHITE: Rgba = Rgba::hex(0xffffff);
const COVER_SYS: Rgba = Rgba::hex(0xffffff).alpha(0xc8 as f32 / 255.0);

/// From one card to the next: a card and the .track gap.
const PITCH: f32 = 432.0;
/// Down to the consoles lifts the rows by a cover's height (.card-art), so
/// the game cards keep their foot at the top of the content.
const CONS_LIFT: f32 = 448.0;
/// Cards wholly on screen right of Start's column, as many as its view has room for: 3 on the
/// TV's 1920, 2 on the handheld's 1600 (a third peeking in). A rail stops scrolling with this
/// many left, so its last card ends whole; a fixed 3 left it cut by the handheld's edge (seen on
/// the unit).
fn visible() -> usize {
    (((view().0 - (SAFE_X + HOME_W + S7) + S6) / PITCH) as usize).max(1)
}

/// What a card on the games rail stands for.
enum Item {
    /// Suspended: Quick Resume, with its frame.
    Resume(&'static model::Recent),
    Recent(&'static model::Recent),
    New(&'static str, &'static str),
    Library,
}

fn items(s: &State) -> Vec<Item> {
    let mut items: Vec<Item> = if s.history {
        model::recent().iter().map(|r| if r.qr { Item::Resume(r) } else { Item::Recent(r) }).collect()
    } else {
        model::catalog().new.iter().map(|&(title, sys)| Item::New(title, sys)).collect()
    };
    items.push(Item::Library);
    items
}

/// The game played last, for the system menu to play it again (its
/// first card when Start shows what was played).
pub(crate) fn last_played(s: &State) -> Option<&'static model::Recent> {
    if !s.history || s.empty {
        return None;
    }
    model::recent().first()
}

/// The game played last played again, as from Start.
pub(crate) fn play_last(s: &mut State) {
    if let Some(r) = last_played(s) {
        play(s, &if r.qr { Item::Resume(r) } else { Item::Recent(r) });
    }
}

/// A game of the rail played (playItem): Quick Resume from memory at once,
/// from the card after a bar.
fn play(s: &mut State, item: &Item) {
    match *item {
        Item::Resume(r) if r.ram && s.in_ram => {
            let title = trf("Wznawiam: {0}", &[r.title]);
            s.toast(Art::Game(r.sys, r.title), &title, tr("Z pamięci, od razu"), model::Tone::Plain);
        }
        Item::Resume(r) => crate::screens::launch(s, r.sys, r.title, true, r.seed, r.ms),
        Item::Recent(r) => crate::screens::launch(s, r.sys, r.title, false, 0, 1200),
        Item::New(title, sys) => {
            let (sys, title) = (model::system_by_id(sys).id, model::game(sys, title).map_or(title, |g| g.title));
            crate::screens::launch(s, sys, title, false, 0, 1200);
        }
        Item::Library => {}
    }
}

impl Item {
    fn game(&self) -> Option<(&'static str, &'static str)> {
        match *self {
            Item::Resume(r) | Item::Recent(r) => Some((r.title, r.sys)),
            Item::New(title, sys) => Some((title, sys)),
            Item::Library => None,
        }
    }

    fn system(&self) -> Option<&'static System> {
        self.game().map(|(_, sys)| model::system_by_id(sys))
    }
}

/// A rail's offset: the focused card in the first slot until the end.
fn rail_offset(i: usize, n: usize) -> f32 {
    -(i.min(n.saturating_sub(visible())) as f32) * PITCH
}

pub fn build(t: &mut Tree, s: &State) {
    if s.empty {
        return welcome(t, s);
    }
    let items = items(s);
    let idx = s.home_idx.min(items.len() - 1);
    // The consoles the card has games for.
    let cons = model::shown_systems();
    let con = s.home_con.min(cons.len().saturating_sub(1));
    let it = &items[idx];
    let on_cons = s.home_row == 1;
    let hue = if on_cons { cons.get(con).map(|sys| sys.hue) } else { it.system().map(|sys| sys.hue) };
    let hue = Rgba::hex(hue.unwrap_or(0x1f6f7a));

    t.el("sect", css().fill().clip().bg(BG), |t| {
        t.wave(Rgba::hex(0x071a1e).mix(hue, 0.46));
        topbar(t, s);
        let (head, lead) = if s.history {
            (tr("Gramy dalej"), tr("Wróć do zawieszonych gier albo odkryj coś nowego w kolekcji.").to_owned())
        } else {
            let (games, consoles) = (gier(model::total()), na_konsolach(model::consoles()));
            (tr("Czas grać"), trf("{0} na {1} czeka na pierwsze uruchomienie.", &[&games, &consoles]))
        };
        t.el("home-col", css().abs().left(SAFE_X).top(TOP).bottom(SAFE_Y).w(HOME_W).col(), |t| {
            t.text("h-xl", h_xl(), &head);
            t.text("lead", css().mt(S5).max_w(MEASURE).fs(T_XS).color(TEXT_2), &lead);
            let hints = css().col().items(AlignItems::FLEX_START).gap(S4).rigid().mt_auto().fs(T_XS).color(TEXT_2);
            t.el("hints hints-col", hints, |t| home_hints(t, s, it));
        });

        let rows = css().abs().left(SAFE_X + HOME_W + S7 - S5).right(0.0).top(TOP - S5).bottom(0.0).clip();
        t.el("rows", rows, |t| {
            let lift = if on_cons { -CONS_LIFT } else { 0.0 };
            let track = css().pad4(S5, 0.0, 0.0, S5).translate(0.0, lift).motion(Motion::Track("rows".into()));
            t.el("rows-track", track, |t| {
                t.el("rail", css().rel(), |t| {
                    let x = rail_offset(idx, items.len());
                    let track = css().flex().gap(S6).translate(x, 0.0).motion(Motion::Track("home".into()));
                    t.el("track", track, |t| {
                        for (i, item) in items.iter().enumerate() {
                            card(t, s, item, i, s.home_row == 0 && i == idx && !s.tabs_focus);
                        }
                    });
                    more(t, idx, items.len(), 192.0);
                });
                t.el("rail rail-cons", css().rel().mt(S7), |t| {
                    let head = css()
                        .flex()
                        .items(AlignItems::BASELINE)
                        .gap(S3)
                        .h(H_S)
                        .mb(S4)
                        .pad4(0.0, SAFE_X, 0.0, 0.0)
                        .fs(T_S)
                        .fw(700.0);
                    t.el("rail-head", head, |t| {
                        t.anon(tr("Twoja biblioteka"));
                        t.text("rail-n", css().color(TEXT_3).fw(400.0), &cons.len().to_string());
                        let at_end = hint_css().ml_auto().align_self(AlignSelf::CENTER).fs(T_XS).fw(400.0);
                        hint_as(t, at_end, &[Btn::Rb], "Wszystkie konsole");
                    });
                    let x = rail_offset(con, cons.len());
                    let track = css().flex().gap(S6).translate(x, 0.0).motion(Motion::Track("cons".into()));
                    t.el("track", track, |t| {
                        for (i, &sys) in cons.iter().enumerate() {
                            let e = Con { id: sys.id, name: sys.name, epic: sys.epic, hue: sys.hue, games: model::games_of(sys.id).len() };
                            con_card(t, &e, Some(sys), &format!("k{i}"), on_cons && i == con && !s.tabs_focus, false);
                        }
                    });
                    more(t, con, cons.len(), 144.0);
                });
            });
        });
    });
}

fn home_hints(t: &mut Tree, s: &State, it: &Item) {
    if s.tabs_focus {
        hint(t, &[Btn::Dpad], "Sekcja");
        hint(t, &[Btn::A], "Wejdź");
        return;
    }
    match it {
        _ if s.home_row == 1 => hint(t, &[Btn::A], "Przeglądaj"),
        Item::Resume(_) => {
            hint(t, &[Btn::A], "Wznów");
            hint(t, &[Btn::Y], "Od nowa");
            hint(t, &[Btn::Menu], "Szczegóły");
        }
        Item::Recent(_) | Item::New(..) => {
            hint(t, &[Btn::A], "Graj");
            hint(t, &[Btn::Menu], "Szczegóły");
        }
        Item::Library => hint(t, &[Btn::A], "Otwórz"),
    }
    hint(t, &[Btn::Lb, Btn::Rb], "Sekcje");
}

/// The arrow at a rail's right edge while more cards follow, on the middle
/// of the art.
fn more(t: &mut Tree, i: usize, n: usize, top: f32) {
    if i >= n.saturating_sub(visible()) {
        return;
    }
    let button = css().abs().right(S7).top(top).grid().place_center().size(H_L, H_L).r(R_PILL);
    t.el("more", button.bg(Rgba::hex(0x0a0a0c).alpha(0xc0 as f32 / 255.0)).color(TEXT), |t| {
        t.icon("", css(), "next", I_M);
    });
}

/// A card: art, then a foot. Unfocused it describes; focused it offers the
/// A action, and for a game its page beside it (Menu, a round button).
fn card(t: &mut Tree, s: &State, it: &Item, i: usize, focus: bool) {
    let mut card = css().rigid().col().size(400.0, 640.0).r(R_PANEL).clip().bg(SURFACE).covers();
    card = card.motion(Motion::Grow(format!("h{i}")));
    if focus {
        card = card.outline(4.0, 4.0, FOCUS).scale(1.03);
    }
    let (tag_icon, tag, line, cta, meta) = match *it {
        Item::Resume(r) => (
            "pause",
            tr("Quick Resume"),
            trf("Grano {0}", &[&r.play]),
            tr("Wznów"),
            if r.ram && s.in_ram { tr("Wraca od razu").to_owned() } else { trf("Wczytanie z karty, {0}", &[tr(r.load)]) },
        ),
        Item::Recent(r) => {
            let meta = if r.sys == "psp" {
                tr("Wczytaj zapis w menu gry.")
            } else {
                tr("Od początku. Zapisy są w szczegółach gry.")
            }.to_owned();
            ("play", tr("Ostatnio grana"), trf("Grano {0}", &[&r.play]), tr("Graj"), meta)
        }
        Item::New(title, sys) => {
            let year = model::game(sys, title).map(|g| g.year).filter(|&y| y > 0);
            let meta = match year {
                Some(y) => format!("{} · {y}", model::system_by_id(sys).name),
                None => model::system_by_id(sys).name.to_owned(),
            };
            ("sparkle", tr("Nowo dodana"), tr("Jeszcze nie grana").into(), tr("Graj"), meta)
        }
        Item::Library => (
            "stack",
            tr("Biblioteka"),
            gier(model::total()),
            tr("Otwórz"),
            format!("{} · {}", konsol(model::consoles()), gier(model::total())),
        ),
    };
    let title = it.game().map_or(tr("Wszystkie konsole"), |(title, _)| title);
    t.el(if focus { "card is-focus" } else { "card" }, card, |t| {
        let art = css().rel().rigid().h(448.0).clip().bg(BLACK);
        t.el("card-art", art, |t| match *it {
            Item::Resume(r) => {
                frame(t, r);
                chip_mark(t, chip_css().abs().left(S4).top(S4), r.sys, f32::INFINITY);
            }
            Item::Recent(r) => cover(t, s, r.title, r.sys),
            Item::New(title, sys) => cover(t, s, title, sys),
            Item::Library => mosaic(t),
        });
        let foot = css().grow(1.0).col().gap(S1).pad(S4, S5);
        t.el("card-foot", foot, |t| {
            t.el("card-act", css().flex().center().h(H_L).mb(S2), |t| {
                if focus {
                    let cta_css = css()
                        .grow(1.0)
                        .flex()
                        .center()
                        .justify(JustifyContent::CENTER)
                        .gap(S3)
                        .h(H_L)
                        .pad4(0.0, S6, 0.0, S3)
                        .r(R_PILL)
                        .bg(TEXT)
                        .fs(T_S)
                        .fw(700.0)
                        .nowrap()
                        .color(ON_TONE);
                    t.el("cta", cta_css, |t| {
                        btn_as(t, Btn::A, g_css(Btn::A).bg(ON_TONE).color(TEXT));
                        t.text("", css(), cta);
                    });
                    // On the handheld a game never played offers A alone: its page stays under Start
                    // in the hints (the owner, on the unit). The TV's card keeps the mockup's.
                    if it.game().is_some() && !(s.handheld && matches!(it, Item::New(..))) {
                        let round = css()
                            .rigid()
                            .flex()
                            .center()
                            .justify(JustifyContent::CENTER)
                            .gap(S3)
                            .size(H_L, H_L)
                            .ml(S3)
                            .r(R_PILL)
                            .bg(VEIL_ON)
                            .fs(T_S)
                            .fw(600.0)
                            .nowrap()
                            .color(TEXT);
                        t.el("cta-2 is-round", round, |t| btn_as(t, Btn::Menu, Css { bg: None, ..g_css(Btn::Menu) }));
                    }
                } else {
                    pill(t, tag, Tone::None, Some(tag_icon), true, "");
                }
            });
            t.text("card-line", css().ellipsis().fs(T_S).fw(700.0).lh(1.2), title);
            t.text("card-meta", css().ellipsis().fs(T_XS).color(TEXT_2), if focus { &meta } else { &line });
        });
    });
}

/// A Quick Resume frame: the game's native frame at the whole-number scale
/// closest to the art's 448 lines, centred, cropped or letterboxed.
fn frame(t: &mut Tree, r: &model::Recent) {
    let g = model::game(r.sys, r.title);
    let ((w, h), path) = match r.frame {
        // The game host's, on the card.
        Some((path, size)) => (size, path.to_owned()),
        None => {
            let size = g.and_then(|g| g.snap).unwrap_or(model::system_by_id(r.sys).res);
            (size, format!("snap/{}.webp", g.map_or("", |g| g.img)))
        }
    };
    let k = (448.0 / f32::from(h)).round().max(1.0);
    let picture = Picture { path, fit: Fit::Fill, shrink: None };
    let centred = css().abs().left_pct(0.5).top_pct(0.5).translate_own(-0.5, -0.5);
    t.picture("frame", centred.size(f32::from(w) * k, f32::from(h) * k), picture);
}

/// Box art (libretro-thumbnails), whole, on the surface, with the console's
/// chip (its mark) at the bottom. TODO: the drawn fallback (colour, shape, title) for
/// games without box art.
fn cover(t: &mut Tree, s: &State, title: &str, sys: &str) {
    let system = model::system_by_id(sys);
    let Some(g) = model::game(sys, title).filter(|g| s.covers && !g.img.is_empty()) else {
        let fallback = css().fill().gradient(160.0, Rgba::hex(system.hue), Rgba::hex(system.hue).mix(BLACK, 0.7));
        t.el("cover cover-lg", fallback.col().justify(JustifyContent::SPACE_BETWEEN).pad(S6, S6).color(WHITE), |t| {
            cover_sys(t, css().fs(T_XS).fw(800.0).ls(0.08).color(COVER_SYS), sys, None);
            t.text("cover-title", css().fs(T_M).fw(800.0).lh(1.04).ls(-0.01), title);
        });
        return;
    };
    let look = hash(title) % 3;
    let class = format!("cover cv-{look} cover-lg is-real");
    let real = css().fill().col().justify(JustifyContent::SPACE_BETWEEN).gap(S2).clip().bg(SURFACE).color(WHITE);
    t.el(&class, real, |t| {
        // The drawn cover's text, hidden under the box art but taking its place, as in the mockup;
        // the second look puts the title first, small, in capitals.
        let sys = css().rel().hidden().fs(T_XS).fw(800.0).ls(0.08).color(COVER_SYS);
        let name = css().rel().hidden().fs(T_M).fw(800.0).lh(1.04).ls(-0.01);
        if look == 1 {
            t.text("cover-title", name.fs(T_S).ls(0.16).upper(), title);
            cover_sys(t, sys, system.id, None);
        } else {
            cover_sys(t, sys, system.id, None);
            t.text("cover-title", name, title);
        }
        let picture = Picture { path: model::boxart(g.img), fit: Fit::Contain, shrink: Some((400, 448)) };
        t.picture("", css().fill(), picture);
        chip_mark(t, chip_css().abs().left(S4).bottom(S4), system.id, f32::INFINITY);
    });
}

/// The mockup's hashOf: a cover's look comes from its title, so a grid does
/// not look stamped.
fn hash(text: &str) -> u32 {
    text.chars().fold(7u32, |h, c| h.wrapping_mul(31).wrapping_add(c as u32))
}

/// The library card's art: every console's colour and short name.
/// Every console with games, a tile in its colour with its logo (mosaic);
/// one fills the card.
fn mosaic(t: &mut Tree) {
    let cons = model::shown_systems();
    let cols = if cons.len() == 1 { 1 } else { 2 };
    let grid = css().fill().grid().cols(vec![taffy_fr(); cols]).gap(S1).bg(BG);
    // The tiles share the card's art, 400 x 448.
    let rows = cons.len().div_ceil(cols).max(1);
    let tile_w = (400.0 - (cols - 1) as f32 * S1) / cols as f32 - 2.0 * S4;
    let tile_h = (448.0 - (rows - 1) as f32 * S1) / rows as f32 - 2.0 * S3;
    t.el("mosaic", grid, |t| {
        for sys in &cons {
            let hue = Rgba::hex(sys.hue);
            // Dark, a touch of the console's colour: the logos are the brands' own, made for near-black.
            let tile = css().grid().pad(S3, S4).gradient(150.0, hue.mix(BG, 0.7), hue.mix(BG, 0.88));
            t.el("", tile, |t| logo(t, "", css(), sys.id, tile_w, tile_h));
        }
    });
}

fn taffy_fr() -> GridTemplateComponent<String> {
    taffy::prelude::fr(1.0)
}

/// A way's picture on the handheld's Start with no games: 270 x 180, so the cards end above the
/// hints.
const WEL_ILLO_W: f32 = 270.0;

/// The ways to add games, for Start with none (WELCOME in makieta.js).
const WELCOME: [(&str, &str, &str, Screen); 3] = [
    (
        "usb-cable",
        "Kablem USB",
        "Konsola pojawi się w komputerze jako dysk SOL. Niczego nie wyłączasz.",
        Screen::GamesUsbWait,
    ),
    (
        "sd-card",
        "Przez kartę SD",
        "Konsola się wyłączy, a kartę włożysz do czytnika w komputerze.",
        Screen::GamesSd,
    ),
    (
        "webui",
        "Przez WebUI",
        "Przeglądarka na komputerze albo telefonie, w sieci domowej. Konsola działa dalej.",
        Screen::Webpanel,
    ),
];

/// A way's picture on this machine: the handheld's own for the cable, the card and the WebUI,
/// where the TV's show the Pi's board.
pub(crate) fn own_picture(s: &State, img: &'static str) -> &'static str {
    match img {
        "usb-cable" if s.handheld => "tsp-usb",
        "sd-card" if s.handheld => "tsp-sd",
        "webui" if s.handheld => "tsp-webui",
        img => img,
    }
}

/// The ways to add games this console has: without a USB drive mode, the
/// card and the WebUI.
fn ways(s: &State) -> Vec<&'static (&'static str, &'static str, &'static str, Screen)> {
    WELCOME.iter().filter(|w| s.usb_disk || w.3 != Screen::GamesUsbWait).collect()
}

/// Start with no games: a greeting and the ways to add them, side by side.
/// Flat black: no game, no colour.
fn welcome(t: &mut Tree, s: &State) {
    let ways = ways(s);
    let idx = s.home_idx.min(ways.len() - 1);
    t.el("sect", css().fill().clip().bg(BG), |t| {
        topbar(t, s);
        let column = css().abs().left(SAFE_X).right(SAFE_X).top(TOP).bottom(BOTTOM).col().center().text_center();
        t.el("welcome", column, |t| {
            t.text("h-xl", h_xl(), tr("Witaj w Sol"));
            let line = tr("Konsola jest gotowa. Brakuje tylko gier: Sol nie ma wbudowanych, wgrywasz własne.");
            t.text("lead", css().mt(S5).ml_auto().mr_auto().color(TEXT_2), line);
            let guide = tr("Na dysku SOL każda konsola ma swój folder, a „Jak dodać gry.txt” mówi, jakie pliki do niego wgrać.");
            t.text("lead", css().ml_auto().mr_auto().color(TEXT_2), guide);
            // The TV's cards, 520 wide, fit neither across nor down the handheld's 1600 x 900
            // (device.rs): there they share the width between the margins, and their pictures,
            // smaller and centred, leave the hints their row (seen on the unit, 2026-11-03).
            let n = ways.len() as f32;
            let (gap, top) = if s.handheld { (S6, S6) } else { (S7, S8) };
            let card_w = if s.handheld { (view().0 - 2.0 * SAFE_X - (n - 1.0) * gap) / n } else { 520.0 };
            t.el("wel-cards", css().flex().gap(gap).mt(top), |t| {
                for (i, (img, title, what, _)) in ways.iter().copied().enumerate() {
                    let focus = i == idx && !s.tabs_focus;
                    let card = css().w(card_w).r(R_PANEL).bg(SURFACE);
                    let mut card = if s.handheld { card.pad4(S4, S5, S5, S5) } else { card.pad4(S5, S6, S6, S6) };
                    card = card.motion(Motion::Grow(format!("w{i}")));
                    if focus {
                        card = card.outline(4.0, 4.0, FOCUS).scale(1.02);
                    }
                    t.el(if focus { "wel-card is-focus" } else { "wel-card" }, card, |t| {
                        let picture = if s.handheld { css().w(WEL_ILLO_W).ml_auto().mr_auto() } else { css().w_full() };
                        illo(t, "", picture, own_picture(s, img));
                        t.text("h-m", h_m().mt(S2), tr(title));
                        t.text("", css().mt(S2).fs(T_XS).color(TEXT_2), tr(what));
                    });
                }
            });
        });
        let hints = css().abs().left(SAFE_X).right(SAFE_X).bottom(SAFE_Y).rigid().flex().center().gap(S7).h(H_L);
        t.el("hints hints-abs", hints.fs(T_XS).color(TEXT_2), |t| {
            if s.tabs_focus {
                hint(t, &[Btn::Dpad], "Sekcja");
                hint(t, &[Btn::A], "Wejdź");
            } else {
                hint(t, &[Btn::A], "Pokaż jak");
                hint(t, &[Btn::Dpad], "Wybierz");
                hint(t, &[Btn::Lb, Btn::Rb], "Sekcje");
            }
        });
    });
}

/// Start's buttons (homeInput); true when the press did something.
pub fn input(s: &mut State, a: Action) -> bool {
    if s.empty {
        match a {
            Action::Left => s.home_idx = s.home_idx.saturating_sub(1),
            Action::Right => s.home_idx = (s.home_idx + 1).min(ways(s).len() - 1),
            Action::Up => s.tabs_focus = true,
            Action::Accept => {
                let ways = ways(s);
                go(s, ways[s.home_idx.min(ways.len() - 1)].3);
            }
            Action::Down | Action::Back | Action::Menu => {}
            _ => return false,
        }
        return true;
    }
    let n = items(s).len();
    if s.home_row == 1 {
        match a {
            Action::Left => s.home_con = s.home_con.saturating_sub(1),
            Action::Right => s.home_con = (s.home_con + 1).min(model::shown_systems().len().saturating_sub(1)),
            // A console's games in the library (openSystem).
            Action::Accept => {
                let Some(sys) = model::shown_systems().get(s.home_con).map(|sys| sys.id) else { return false };
                s.lib_sys = model::entries_of(s.history).iter().position(|e| e.id == sys).unwrap_or(0);
                s.lib_games = true;
                crate::screens::go(s, Screen::Library);
            }
            Action::Up => s.home_row = 0,
            _ => return false,
        }
        return true;
    }
    let items = items(s);
    match a {
        Action::Left => s.home_idx = s.home_idx.saturating_sub(1),
        Action::Right => s.home_idx = (s.home_idx + 1).min(n - 1),
        Action::Up => s.tabs_focus = true,
        Action::Down if !s.empty => s.home_row = 1,
        Action::Menu => match items[s.home_idx.min(n - 1)].game() {
            Some((title, sys)) => {
                let (sys, title) = (model::system_by_id(sys).id, model::game(sys, title).map_or(title, |g| g.title));
                crate::screens::game::open(s, sys, title, model::Screen::Home);
            }
            None => return false,
        },
        // From its title screen, asked first, as on its page.
        Action::Y => match &items[s.home_idx.min(n - 1)] {
            it @ Item::Resume(_) => {
                let (title, sys) = it.game().expect("a Quick Resume is a game's");
                let (sys, title) = (model::system_by_id(sys).id, model::game(sys, title).map_or(title, |g| g.title));
                crate::screens::game::start_over(s, sys, title);
            }
            _ => return false,
        },
        Action::Accept => match items[s.home_idx.min(n - 1)] {
            Item::Library => {
                s.lib_games = false;
                crate::screens::go(s, model::Screen::Library);
            }
            ref game => play(s, game),
        },
        _ => return false,
    }
    true
}
