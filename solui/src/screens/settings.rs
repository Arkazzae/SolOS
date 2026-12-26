//! Ustawienia (settingsHtml and settingsInput in makieta.js): the categories
//! on the left, the page of the one in focus on the right; right or A goes
//! into the page. Flat black, no wave: here colour would mean nothing. Focus
//! is a white fill.

use crate::batch::Rgba;
use crate::input::Action;
use crate::model::{
    Art, Cec, Kb, Kind, Modal, NetAsk, OnA, PROFILES_MAX, Power, RES_KEEP, SETTINGS, Screen, Setting, State, Tone, UserCmd, settings, tr,
    trf,
};
use crate::screens::keyboard::{self, Out};
use crate::screens::network::{back_to_settings, open_wifi};
use crate::screens::setup::setup;
use crate::screens::{cloud_sync, go};
use crate::screens::common::*;
use crate::ui::*;
use crate::users;

/// Text on a focused (white) row: ink, the secondary parts at 69%.
const ON_FOCUS_2: Rgba = Rgba::hex(0x0a0a0c).alpha(0xb0 as f32 / 255.0);
/// The accent and the red, darker, on a focused row.
const ON_FOCUS_WARN: Rgba = Rgba::hex(0xc2410c);
const ON_FOCUS_DANGER: Rgba = Rgba::hex(0xc4161c);

/// What the console cannot do yet, which its own run does not show: the
/// RetroAchievements page's hardcore mode, which RetroAchievements gives
/// only an emulator it has approved (docs/cheevos.md); softcore
/// it is.
const NOT_YET: [&str; 1] = ["ra.mode"];

/// What the console's own run says instead of the mockup's texts, its
/// Wi-Fi joined while a network is saved (S41wifi), where the mockup's
/// radio comes on only to fetch.
const ON_CONSOLE: [(&str, &str); 4] = [
    (
        "Wi-Fi zakłóca łączność z padem, więc jest wyłączone i włącza się tylko na czas pobierania.",
        "Sieć domowa dla WebUI, okładek, chmury i aktualizacji. Wi-Fi i pad dzielą jedno radio, więc gdy coś się pobiera, pad może reagować wolniej.",
    ),
    (
        "Wi-Fi włączy się na czas pobierania z libretro-thumbnails, potem się wyłączy. Pad może wtedy reagować wolniej.",
        "Okładki są na karcie i działają bez sieci. Tu pobierzesz przez Wi-Fi te, których brakuje: z Twojej chmury, potem z libretro-thumbnails. Pad może wtedy reagować wolniej.",
    ),
    (
        "Po wyjściu z gry Wi-Fi włącza się na kilka sekund i wysyła nowe zapisy. Zapisy z innych konsol pobiera przy budzeniu.",
        "Po wyjściu z gry wysyła nowe zapisy przez Wi-Fi. Zapisy z innych konsol pobiera po grze i przy budzeniu.",
    ),
    ("Włączy Wi-Fi na chwilę.", "Wysyła nowe zapisy przez Wi-Fi."),
];

/// The help under a TV row while the TV does not answer over HDMI-CEC
/// (NO_CEC): why, and what to do.
const NO_CEC: &str = "Telewizor nie odpowiada przez HDMI-CEC. Włącz CEC w jego menu (Anynet+, Bravia Sync, SimpLink), a konsola sprawdzi go znowu, gdy tu wrócisz.";

/// What a handheld says instead, before ON_CONSOLE: its own buttons are on
/// no radio, and its U-Boot starts a new system with no trial to fall back
/// from (docs/ui.md).
const ON_HANDHELD: [(&str, &str); 2] = [
    (
        "Wi-Fi włączy się na czas pobierania z libretro-thumbnails, potem się wyłączy. Pad może wtedy reagować wolniej.",
        "Okładki są na karcie i działają bez sieci. Tu pobierzesz przez Wi-Fi te, których brakuje: z Twojej chmury, potem z libretro-thumbnails.",
    ),
    (
        "Plik aktualizacji wgrywasz w WebUI, w zakładce Konsola. Konsola uruchomi nowy system na próbę.",
        "Plik aktualizacji wgrywasz w WebUI, w zakładce Konsola. Po wgraniu konsola uruchomi się z nowym systemem.",
    ),
];

/// A text as the console's own run says it, or the handheld's.
fn said(s: &State, text: &'static str) -> &'static str {
    let own = |table: &[(&'static str, &'static str)]| table.iter().find(|(mockup, _)| *mockup == text).map(|&(_, own)| own);
    let handheld = if s.handheld { own(&ON_HANDHELD) } else { None };
    let console = if s.console || s.handheld { own(&ON_CONSOLE) } else { None };
    handheld.or(console).unwrap_or(text)
}

/// Whether a category shows: Podkręcanie only on a board that offers an overclock (model::Oc).
fn shown_cat(s: &State, i: usize) -> bool {
    let name = settings(s)[i].name;
    // On a handheld too, whose settings show only what works.
    !((s.console || s.handheld) && NOT_YET.contains(&name))
        && (name != OC || s.oc.offer > 0)
        && (name != PROFILES || !s.profiles.is_empty())
}

/// Podkręcanie's name, which the console's side (App::overclock) knows its page by.
pub(crate) const OC: &str = "Podkręcanie";

/// Profile's name: the page the system menu's row and the screens of a profile's name come back to. It shows where the
/// card has profiles (State::profiles), not in the mockup's.
pub(crate) const PROFILES: &str = "Profile";

/// How many profile or controller rows the TV's page shows at once, round the one in focus.
const ROWS_SHOWN: usize = 6;

/// Whether a row of a category shows: Pady i gracze's players while their
/// pads are here (screens::players::shown), Profile's rows of the profiles there are.
pub(crate) fn shown_opt(s: &State, cat: usize, i: usize) -> bool {
    let o = &settings(s)[cat].opts[i];
    !((s.console || s.handheld) && NOT_YET.contains(&o.id))
        && crate::screens::players::shown(s, o.id)
        && profile_row_shows(s, o.on_a)
}

/// Whether a row of Profile shows: one for each profile, Dodaj profil while there is room, Ten pad
/// wybiera ten profil for a press of a pad that can be told apart (not the TV's remote or a keyboard, which
/// come with no id, nor the handheld's own buttons), Usuń profil unless it is the only one.
fn profile_row_shows(s: &State, on_a: OnA) -> bool {
    match on_a {
        OnA::Profile(n) => n < s.profiles.len(),
        OnA::ProfileAdd => s.profiles.len() < PROFILES_MAX,
        OnA::ProfilePad => s.pressed_by.as_deref().is_some_and(|pad| pad != crate::input::BUILTIN),
        OnA::ProfileDelete => s.profiles.len() > 1,
        _ => true,
    }
}

/// The row in focus gone from view (a player's row, their pad gone): the
/// focus on the shown row before it.
pub(crate) fn refocus(s: &mut State) {
    if s.screen == Screen::Settings && s.in_page && !shown_opt(s, s.set_idx, s.set_opt) {
        let len = settings(s)[s.set_idx].opts.len();
        let at = next_shown(s.set_opt, -1, len, |i| shown_opt(s, s.set_idx, i));
        s.set_opt = at;
    }
}

/// The next shown index from `at` by `step`, over `len`; `at` itself when
/// none is.
fn next_shown(at: usize, step: isize, len: usize, shown: impl Fn(usize) -> bool) -> usize {
    let mut i = at as isize + step;
    while (0..len as isize).contains(&i) {
        if shown(i as usize) {
            return i as usize;
        }
        i += step;
    }
    at
}

pub fn build(t: &mut Tree, s: &State) {
    let c = &settings(s)[s.set_idx.min(settings(s).len() - 1)];
    let in_page = s.in_page && !s.tabs_focus;
    t.el("sect", css().fill().clip().bg(BG), |t| {
        topbar(t, s);
        let grid = css().abs().left(SAFE_X).right(SAFE_X).top(TOP).bottom(BOTTOM).grid().gap(S9);
        t.el("set", grid.cols(vec![taffy::prelude::length(520.0), taffy::prelude::minmax(length0(), fr1())]), |t| {
            t.el("set-cats", css().grid().align_content(AlignContent::START).gap(S1), |t| {
                for (i, cat) in settings(s).iter().enumerate().filter(|&(i, _)| shown_cat(s, i)) {
                    let height = if s.handheld { H_L } else { H_XL };
                    let row = css().flex().center().gap(S5).h(height).pad(0.0, S5).r(R_CONTROL).fs(T_S).fw(600.0);
                    let (class, row) = match () {
                        _ if i != s.set_idx => ("set-cat", row.color(TEXT_2)),
                        _ if in_page || s.tabs_focus => ("set-cat is-on", row.bg(VEIL_ON).color(TEXT)),
                        _ => ("set-cat is-focus", row.bg(TEXT).color(ON_TONE)),
                    };
                    t.el(class, row, |t| {
                        t.icon("", css(), cat.icon, I_M);
                        t.text("", css(), tr(cat.name));
                    });
                }
            });
            t.el("set-page", css().col().shrinks(), |t| {
                t.el("set-head", css().pad4(S2, S5, S6, S5).border_bottom(2.0, HAIR), |t| {
                    t.text("h-l", h_l(), tr(c.name));
                    t.text("lead", css().mt(S3).max_w(MEASURE).fs(T_XS).color(TEXT_2), tr(said(s, c.desc)));
                });
                t.el("set-list", css().grid().gap(S1).mt(S5), |t| {
                    let opts: Vec<_> = c.opts.iter().enumerate().filter(|&(i, _)| shown_opt(s, s.set_idx, i)).collect();
                    let take = match () {
                        _ if s.handheld => 5,
                        _ if matches!(c.name, PROFILES | "Pady i gracze") => ROWS_SHOWN,
                        _ => opts.len(),
                    };
                    let at = opts.iter().position(|(i, _)| *i == s.set_opt).unwrap_or(0);
                    let from = at.saturating_sub(2).min(opts.len().saturating_sub(take));
                    for (i, o) in opts.into_iter().skip(from).take(take) {
                        row(t, s, o, s.values[s.set_idx][i], in_page && i == s.set_opt);
                    }
                });
                let help = match c.opts.get(s.set_opt).filter(|_| in_page) {
            Some(o) if o.cec && !s.cec => NO_CEC,
            Some(o) => said(s, o.help),
            None => "",
        };
                let lines = css().mt_auto().min_h(3.0 * T_XS * 1.3).max_w(MEASURE).pad(0.0, S5).fs(T_XS).color(TEXT_2);
                t.text("set-help", lines, tr(help));
            });
        });
        let hints = css().abs().left(SAFE_X).right(SAFE_X).bottom(SAFE_Y).rigid().flex().center().gap(S7).h(H_L);
        t.el("hints hints-abs", hints.fs(T_XS).color(TEXT_2), |t| settings_hints(t, s, in_page));
    });
}

fn length0() -> taffy::MinTrackSizingFunction {
    taffy::prelude::length(0.0)
}

fn fr1() -> taffy::MaxTrackSizingFunction {
    taffy::prelude::fr(1.0)
}

/// A setting's row: its name, then its value, switch or chevron.
fn row(t: &mut Tree, s: &State, o: &Setting, value: usize, focus: bool) {
    let off = o.cec && !s.cec;
    let warn = (o.warn)(s);
    let class = format!(
        "set-row{}{}{}{}",
        if focus { " is-focus" } else { "" },
        if warn { " is-warn" } else { "" },
        if o.danger { " is-danger" } else { "" },
        if off { " is-off" } else { "" }
    );
    let height = if s.handheld { H_L } else { H_XL };
    let mut row = css().flex().center().gap(S5).h(height).pad(0.0, S5).r(R_CONTROL).fs(T_S);
    if focus {
        row = row.bg(TEXT).color(ON_TONE);
    } else if off {
        row = row.color(TEXT_3);
    }
    // The name and the value take the row's tone: orange, red, darker on white.
    let tone = match (focus, warn, o.danger) {
        (false, true, _) => Some(ACCENT),
        (false, _, true) => Some(DANGER),
        (true, true, _) => Some(ON_FOCUS_WARN),
        (true, _, true) => Some(ON_FOCUS_DANGER),
        _ => None,
    };
    let secondary = tone.unwrap_or(if focus { ON_FOCUS_2 } else { TEXT_2 });
    t.el(&class, row, |t| {
        let key = css().grow(1.0).shrinks().ellipsis();
        let label = match o.on_a {
            OnA::Profile(n) => s.profiles.get(n).map(users::display_name).unwrap_or_default(),
            _ => tr(o.key).to_owned(),
        };
        t.text("set-k", if let Some(c) = tone { key.color(c) } else { key }, &label);
        let v = css().rigid().color(secondary);
        if off {
            t.text("set-v", v, tr("Niedostępne"));
            return;
        }
        match o.kind {
            Kind::Toggle(_) => switch(t, value == 1, focus),
            Kind::Choice(vals, _) if focus => choice_in_focus(t, v, tr(vals[value.min(vals.len() - 1)].1)),
            Kind::Choice(vals, _) => t.text("set-v set-choice", v, tr(vals[value.min(vals.len() - 1)].1)),
            Kind::Info | Kind::Action => {
                let shown = (o.value)(s);
                if !shown.is_empty() {
                    t.text("set-v", v, &shown);
                }
                if matches!(o.kind, Kind::Action) {
                    let chev = css().rigid().flex().color(if focus { ON_FOCUS_2 } else { TEXT_3 });
                    t.el("set-chev", chev, |t| t.icon("", css(), "next", I_S));
                }
            }
        }
    });
}

/// A choice with focus, between ◂ and ▸ (the mockup's ::before and ::after,
/// in a fallback font: here the same triangles, from the icon atlas, in
/// boxes as wide as the glyphs, on the text's baseline).
pub(crate) fn choice_in_focus(t: &mut Tree, v: Css, label: &str) {
    let font = Font { size: T_S, ..Font::TV };
    let top = font.baseline() - 1042.0 / 2048.0 * T_S;
    t.el("set-v set-choice", v.flex(), |t| {
        for (i, icon) in ["triLeft", "triRight"].into_iter().enumerate() {
            if i == 1 {
                t.anon(label);
            }
            let side = if i == 0 { css().mr(S4) } else { css().ml(S4) };
            t.el("", side.rel().rigid().size(1028.0 / 2048.0 * T_S, font.line_px()), |t| {
                t.icon("", css().abs().left(0.0).top(top), icon, 15);
            });
        }
    });
}

/// .switch: a track and a knob, on to the right in white.
pub(crate) fn switch(t: &mut Tree, on: bool, focus: bool) {
    let (track, knob) = match (on, focus) {
        (false, false) => (SURFACE_3, TEXT_3),
        (true, false) => (TEXT, BG),
        (false, true) => (Rgba::hex(0x0a0a0c).alpha(0x26 as f32 / 255.0), Rgba::hex(0x0a0a0c).alpha(0x80 as f32 / 255.0)),
        (true, true) => (BG, TEXT),
    };
    let class = if on { "switch is-on" } else { "switch" };
    t.el(class, css().rel().rigid().size(64.0, 36.0).r(R_PILL).bg(track), |t| {
        let at = if on { 28.0 } else { 0.0 };
        t.leaf("", css().abs().left(4.0).top(4.0).size(28.0, 28.0).r(R_PILL).bg(knob).translate(at, 0.0));
    });
}

fn settings_hints(t: &mut Tree, s: &State, in_page: bool) {
    if s.tabs_focus {
        hint(t, &[Btn::Dpad], "Sekcja");
        hint(t, &[Btn::A], "Wejdź");
        return;
    }
    if !in_page {
        hint(t, &[Btn::A], "Otwórz");
        hint(t, &[Btn::B], "Start");
        hint(t, &[Btn::Lb, Btn::Rb], "Sekcje");
        return;
    }
    let o = &settings(s)[s.set_idx].opts[s.set_opt];
    match o.kind {
        Kind::Choice(..) => hint(t, &[Btn::Dpad], "Zmień"),
        Kind::Toggle(_) if !(o.cec && !s.cec) => {
            hint(t, &[Btn::A], if s.values[s.set_idx][s.set_opt] == 1 { "Wyłącz" } else { "Włącz" })
        }
        Kind::Action => hint(t, &[Btn::A], "Otwórz"),
        _ => {}
    }
    hint(t, &[Btn::B], "Wstecz");
}

/// The settings' buttons (settingsInput); true when the press did something.
pub fn input(s: &mut State, a: Action) -> bool {
    let c = &settings(s)[s.set_idx];
    if s.in_page {
        let o = &c.opts[s.set_opt];
        let value = &mut s.values[s.set_idx][s.set_opt];
        let host = s.host;
        let mut shader_cmd = None;
        let mut step = |d: isize| {
            if let Kind::Choice(vals, _) = o.kind {
                let next = (*value as isize + d).rem_euclid(vals.len() as isize) as usize;
                *value = next;
                if o.id == "video.shader" && host {
                    shader_cmd = Some(crate::model::HostCmd::Shader(vals[next].0));
                }
            }
        };
        let choice = matches!(o.kind, Kind::Choice(..));
        // Rozdzielczość asks first (ResChange): switching costs seconds of black, so no stray
        // press does it.
        if o.id == "video.resolution" && matches!(a, Action::Left | Action::Right | Action::Accept) {
            (s.modal, s.focus) = (Some(Modal::ResChange), 1);
            return true;
        }
        match a {
            Action::Up => s.set_opt = next_shown(s.set_opt, -1, c.opts.len(), |i| shown_opt(s, s.set_idx, i)),
            Action::Down => s.set_opt = next_shown(s.set_opt, 1, c.opts.len(), |i| shown_opt(s, s.set_idx, i)),
            Action::Left if choice => step(-1),
            Action::Right if choice => step(1),
            Action::Left | Action::Back => s.in_page = false,
            Action::Accept if choice => step(1),
            Action::Accept if matches!(o.kind, Kind::Toggle(_)) && !(o.cec && !s.cec) => *value = 1 - *value,
            Action::Accept if matches!(o.kind, Kind::Action) => action(s, o, c.icon),
            // A TV row unavailable: the TV asked again (ask_tv), its CEC perhaps just turned on.
            Action::Accept if o.cec && !s.cec => ask_tv(s),
            Action::Accept | Action::Right => {}
            _ => return false,
        }
        if let Some(cmd) = shader_cmd {
            s.host_cmds.push_back(cmd);
        }
        // Skalowanie, Proporcje and Tło: the paused game's next frame fills the screen so.
        let picture = matches!(o.id, "video.scaling" | "video.aspect" | "video.background");
        if host && choice && picture && matches!(a, Action::Left | Action::Right | Action::Accept) {
            let (size, aspect, background) = s.picture();
            s.host_cmds.push_back(crate::model::HostCmd::Picture(size, aspect, background));
        }
        return true;
    }
    match a {
        Action::Up if s.set_idx == 0 => s.tabs_focus = true,
        Action::Up => s.set_idx = next_shown(s.set_idx, -1, settings(s).len(), |i| shown_cat(s, i)),
        Action::Down => s.set_idx = next_shown(s.set_idx, 1, settings(s).len(), |i| shown_cat(s, i)),
        Action::Accept | Action::Right => {
            s.in_page = true;
            s.set_opt = 0;
        }
        Action::Back => s.screen = Screen::Home,
        _ => return false,
    }
    if matches!(a, Action::Up | Action::Down | Action::Accept | Action::Right) {
        ask_tv(s);
    }
    true
}

/// The Telewizor page in view on the console's own run with no TV that
/// answered yet: sold asks again, as the TV may have been off, on another
/// input or with CEC off at the start.
pub(crate) fn ask_tv(s: &mut State) {
    if s.console && !s.cec && settings(s)[s.set_idx].name == "Telewizor" {
        s.net_asks.push(NetAsk::Cec(Cec::Status));
    }
}

/// Back from pairing a pad opened here, on its row.
pub fn pairing_closed(s: &mut State) {
    s.pair_settings = false;
    go(s, Screen::Settings);
    s.in_page = true;
}

/// A on an action row: what the row opens or does.
fn action(s: &mut State, o: &Setting, icon: &'static str) {
    match o.on_a {
        OnA::Go(screen) => go(s, screen),
        // The first run's pairing screens, back here when done.
        OnA::Pair if s.console || s.handheld => {
            s.pair_settings = true;
            go(s, Screen::Pair);
        }
        OnA::Wifi => open_wifi(s, Screen::Settings),
        OnA::Party => super::party::open(s),
        OnA::Players => crate::screens::players::open(s),
        OnA::Overclock => crate::screens::overclock::open(s),
        OnA::Cloud => match s.cloud.clone() {
            Some(name) => s.toast(Art::Icon("cloud"), &name, tr("Rozłączysz go w WebUI, w zakładce Konsola"), Tone::Plain),
            None => go(s, Screen::CloudLink),
        },
        // On the console, logging out asks first; the mockup's leads to its WebUI.
        OnA::RaAccount if s.net && s.ra.is_some() => {
            s.modal = Some(Modal::RaOut);
            s.focus = 1;
        }
        OnA::RaAccount => match s.ra.clone() {
            Some((user, pts)) => {
                s.toast(Art::Icon("trophy"), &user, &crate::model::trf("{0} pkt · wylogujesz się w WebUI", &[&pts.to_string()]), Tone::Plain)
            }
            None => {
                s.ra_from_game = false;
                go(s, Screen::RaLogin);
            }
        },
        // On the console: the saves to the cloud and the unlocks to RetroAchievements, each that has somewhere to go.
        OnA::SendNow if s.net && (s.cloud.is_some() || (s.ra.is_some() && s.ra_queue > 0)) => {
            if s.ra.is_some() && s.ra_queue > 0 && s.wifi_net.is_some() {
                s.net_asks.push(crate::model::NetAsk::RaSend);
            }
            if s.cloud.is_some() || s.wifi_net.is_none() {
                crate::screens::network::sync(s);
            }
        }
        OnA::SendNow if s.cloud.is_some() || s.ra_queue > 0 => cloud_sync(s),
        // No cloud to send to and nothing waiting: linking one, as the Chmura row does.
        OnA::SendNow => go(s, Screen::CloudLink),
        OnA::Covers if s.net => crate::screens::network::covers(s),
        // The mockup's: as the console's, the radio on while the covers come.
        OnA::Covers => {
            s.wifi = true;
            s.toast(Art::Icon("download"), tr("Pobieram okładki"), tr("Z libretro-thumbnails, po nazwach plików"), Tone::Plain);
            s.later.push((3.0, crate::model::Later::Covered));
        }
        // The console's own card, read again.
        // The card read again, the console's, and how many games are on it (the mockup's own).
        OnA::Rescan => {
            if crate::screens::rescan(s) {
                s.net_asks.push(crate::model::NetAsk::Games);
            }
            let n = crate::model::total();
            let sub = format!("{n} {}", crate::model::plural(n, "gra", "gry", "gier"));
            s.toast(Art::Icon("sd"), "Karta przeszukana", &sub, Tone::Plain);
        }
        OnA::TimeSync => {
            s.toast(Art::Icon("history"), tr("Synchronizuję czas"), tr("Pobieram z serwera NTP..."), Tone::Plain);
            s.net_asks.push(crate::model::NetAsk::Time);
        }
        // The safe answer in focus.
        OnA::Ask(modal) => {
            s.modal = Some(modal);
            s.focus = 1;
        }
        OnA::Profile(n) => {
            if let Some(profile) = s.profiles.get(n).filter(|p| p.id != s.user) {
                s.user_cmd = Some(UserCmd::Switch(profile.id));
            }
        }
        OnA::ProfileAdd if s.profiles.len() < PROFILES_MAX => name_open(s, false),
        OnA::ProfileRename if !s.profiles.is_empty() => name_open(s, true),
        OnA::ProfilePad => {
            if let Some(pad) = s.pressed_by.clone().filter(|pad| pad != crate::input::BUILTIN) {
                let bound = crate::screens::pad_bound(s, &pad);
                s.user_cmd = Some(if bound { UserCmd::Unbind(pad) } else { UserCmd::Bind(pad) });
            }
        }
        // Asked first, the safe answer in focus; the only profile stays.
        OnA::ProfileDelete if s.profiles.len() > 1 => {
            s.modal = Some(Modal::ProfileDelete);
            s.focus = 1;
        }
        OnA::ProfileAdd | OnA::ProfileRename | OnA::ProfileDelete => {}
        OnA::Notify | OnA::Pair => {
            let tone = if o.danger { Tone::Danger } else if (o.warn)(s) { Tone::Accent } else { Tone::Plain };
            s.toast(Art::Icon(icon), o.key, "W makiecie bez dalszego ekranu", tone);
        }
    }
}

/// Asking before restarting or powering off (sys-restart, sys-off): what
/// it means, then the two answers, the safe one in focus.
pub fn modal(t: &mut Tree, s: &State, modal: Modal) {
    use crate::screens::common::Tone;
    let (now, before) = resolutions(s);
    let (icon, tone, title, why, yes, no): (_, _, String, String, String, &str) = match modal {
        Modal::SysOff => (
            "power",
            Tone::Danger,
            tr("Wyłączyć całkowicie?").into(),
            if s.handheld {
                tr("Włączysz ją ponownie przyciskiem zasilania. Na co dzień naciśnij go krótko, żeby konsola zasnęła.")
            } else {
                tr("Pad jej nie obudzi: żeby ją włączyć, odłącz zasilanie i podłącz je znowu. Na co dzień przytrzymaj przycisk Xbox, a konsola zaśnie.")
            }.into(),
            tr("Wyłącz").into(),
            "Zostaw",
        ),
        // Switching (now is the one set, before the other), then keeping it: the one before
        // comes back after RES_KEEP seconds unless kept.
        Modal::ResChange => (
            "frame",
            Tone::None,
            trf("Przełączyć na {0}?", &[before]),
            trf("Ekran zgaśnie na 1–3 s i menu wróci w nowej rozdzielczości. Jeśli obraz nie wróci, poczekaj 15 s: konsola sama wróci do {0}.", &[now]),
            tr("Przełącz").into(),
            "Zostaw",
        ),
        Modal::RaOut => (
            "trophy",
            Tone::None,
            tr("Wylogować z RetroAchievements?").into(),
            trf("Konsola zapomni konto {0}. Odblokowania, które czekają, wyślą się, gdy znowu się na nie zalogujesz.", &[s.ra.as_ref().map_or("", |(user, _)| user)]),
            tr("Wyloguj").into(),
            "Zostaw",
        ),
        Modal::ProfileDelete => (
            "trash",
            Tone::Danger,
            trf("Usunąć profil {0}?", &[&current_name(s)]),
            tr("Jego zapisy, ulubione i dziennik znikną z konsoli.").into(),
            tr("Usuń").into(),
            "Anuluj",
        ),
        Modal::ResKeep => {
            let left = s.res_left.unwrap_or(RES_KEEP).ceil().max(1.0).to_string();
            let why = trf("Jeśli dobrze widać ten ekran, wybierz Zostaw. Za {0} s konsola wróci do {1}.", &[&left, before]);
            ("frame", Tone::None, trf("Zostawić {0}?", &[now]), why, trf("Zostaw {0}", &[now]), "Wróć")
        }
        _ => (
            "restart",
            Tone::None,
            tr("Uruchomić ponownie?").into(),
            tr("Konsola wróci na Start za kilkanaście sekund. Gry, zapisy i ustawienia zostają na karcie.").into(),
            tr("Uruchom ponownie").into(),
            "Zostaw",
        ),
    };
    let second = match modal {
        Modal::ResKeep => trf("Wróć do {0}", &[before]),
        Modal::ProfileDelete => tr("Anuluj").into(),
        _ => tr("Zostaw").into(),
    };
    let frame = css().abs().left_pct(0.5).top_pct(0.5).translate_own(-0.5, -0.5).w(1040.0).grid();
    let cols = vec![taffy::prelude::length(128.0), taffy::prelude::fr(1.0)];
    t.el("modal", frame.cols(cols).gap(S7).items(AlignItems::START).pad(S8, S8).r(R_PANEL).bg(SURFACE), |t| {
        ic(t, icon, tone, true, css());
        t.el("", css(), |t| {
            t.text("h-m", h_m(), &title);
            t.text("lead", lead().mt(S3), &why);
            opts_on(t, css().mt(S6), &[(&yes, "", None), (&second, "", None)], s.focus, BG);
            let hints = css().rigid().flex().center().gap(S7).h(H_L).mt(S5).fs(T_XS).color(TEXT_2);
            t.el("hints modal-hints", hints, |t| {
                hint(t, &[Btn::A], "Wybierz");
                hint(t, &[Btn::B], no);
            });
        });
    });
}

/// Its buttons (modalPick). Restarting shows the boot screen, powering off
/// its own; the console's own run then does it (App::passed), as it does
/// for the card to come out (setup::input).
pub fn modal_input(s: &mut State, a: Action) -> bool {
    let modal = s.modal;
    match a {
        Action::Up | Action::Down => s.focus = usize::from(a == Action::Down),
        Action::Back if modal == Some(Modal::ResKeep) => res_back(s),
        Action::Back => s.modal = None,
        Action::Accept => {
            s.modal = None;
            match (modal, s.focus) {
                // Switched: on the console the frontend starts again in it (main.rs), the try kept
                // on the card across that (App::rebuild), and asks there; else it asks at once.
                (Some(Modal::ResChange), 0) => {
                    flip_resolution(s);
                    s.res_try = true;
                    if !s.console {
                        (s.res_left, s.modal, s.focus) = (Some(RES_KEEP), Some(Modal::ResKeep), 0);
                    }
                }
                (Some(Modal::RaOut), 0) => s.net_asks.push(crate::model::NetAsk::RaLogout),
                (Some(Modal::ProfileDelete), 0) => s.user_cmd = Some(UserCmd::Remove),
                (Some(Modal::ResKeep), 0) => (s.res_try, s.res_left) = (false, None),
                (Some(Modal::ResKeep), _) => res_back(s),
                (_, 1..) => {}
                (Some(Modal::SysOff), _) => {
                    go(s, Screen::PowerOff);
                    s.power = s.console.then_some(Power::Off);
                }
                _ => {
                    go(s, Screen::Boot);
                    s.power = s.console.then_some(Power::Reboot);
                }
            }
        }
        _ => return false,
    }
    true
}

/// Settings › Obraz › Rozdzielczość: its category and row, on the TV (a handheld has none).
fn resolution_row() -> (usize, usize) {
    let row = |(c, cat): (usize, &crate::model::Category)| cat.opts.iter().position(|o| o.id == "video.resolution").map(|o| (c, o));
    SETTINGS.iter().enumerate().find_map(row).unwrap_or((0, 2))
}

/// The resolution set now, and the other one.
fn resolutions(s: &State) -> (&'static str, &'static str) {
    let (c, o) = resolution_row();
    let Kind::Choice(vals, _) = SETTINGS[c].opts[o].kind else { return ("1080p", "720p") };
    let now = s.values[c][o].min(1);
    (vals[now].1, vals[1 - now].1)
}

fn flip_resolution(s: &mut State) {
    let (c, o) = resolution_row();
    s.values[c][o] = 1 - s.values[c][o].min(1);
}

/// Back to the resolution before, not kept (B, Wróć, or RES_KEEP seconds
/// with no answer): on the console the frontend starts again in it.
pub(crate) fn res_back(s: &mut State) {
    flip_resolution(s);
    (s.res_try, s.res_left, s.modal) = (false, None, None);
}

/// The current profile's name as the screens say it.
fn current_name(s: &State) -> String {
    s.profiles.iter().find(|p| p.id == s.user).map(users::display_name).unwrap_or_default()
}

/// The keyboard for a profile's name (Dodaj profil with none, Zmień nazwę with the current one's), over
/// the setup's frame, as the Wi-Fi's password and the game search have it.
fn name_open(s: &mut State, renames: bool) {
    s.profile_renames = renames;
    s.profile_name = match s.profiles.iter().find(|p| p.id == s.user) {
        Some(current) if renames => current.name.clone(),
        _ => String::new(),
    };
    s.kb = Kb::default();
    go(s, Screen::ProfileName);
}

pub(crate) fn name_build(t: &mut Tree, s: &State) {
    let body = |t: &mut Tree| {
        t.el("wifi-pass", css().col().center(), |t| {
            t.text("h-l", h_l(), tr("Nazwa profilu"));
            keyboard::field(t, &s.kb, &s.profile_name, false);
            keyboard::keys(t, &s.kb, "Zapisz", false);
        });
    };
    setup(t, s, None, body, |t| keyboard::hints(t, "Zapisz"));
}

/// The keys of the name's keyboard: R2 (the key that says Zapisz) keeps the name and leaves the keyboard
/// for the list, B leaves it with nothing done. The name is no longer than a name can be.
pub(crate) fn name_input(s: &mut State, a: Action) -> bool {
    match keyboard::input(&mut s.kb, &mut s.profile_name, a, false) {
        Out::Done => {
            let name = users::clean_name(&s.profile_name);
            s.user_cmd = Some(if s.profile_renames { UserCmd::Rename(name) } else { UserCmd::Add(name) });
            name_close(s);
        }
        Out::Back => name_close(s),
        Out::Taken => {
            if s.profile_name.chars().count() > users::NAME_CHARS {
                s.profile_name = s.profile_name.chars().take(users::NAME_CHARS).collect();
            }
        }
        Out::Ignored => return false,
    }
    true
}

/// Back to the list, on the row that opened the keyboard.
fn name_close(s: &mut State) {
    let opened_by = if s.profile_renames { OnA::ProfileRename } else { OnA::ProfileAdd };
    let page = settings(s).iter().find(|c| c.name == PROFILES);
    let row = page.and_then(|c| c.opts.iter().position(|o| o.on_a == opened_by));
    back_to_settings(s, PROFILES, row.unwrap_or(0));
}
