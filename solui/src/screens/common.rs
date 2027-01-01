//! Pieces every screen uses, as the mockup's shared fragments and their CSS:
//! pad button glyphs (.g), hints, pills, icon tiles, the brand, the status
//! pill and the sections' top bar.

// Every glyph the mockup has; the screens ported so far do not use them all.
#![allow(dead_code)]


use crate::batch::Rgba;
use crate::model::{State, System, TABS, gier, tr};
use crate::ui::*;

/// A pad button, as the mockup's BTN draws it.
#[derive(Clone, Copy, PartialEq)]
pub enum Btn {
    A,
    B,
    X,
    Y,
    Lb,
    Rb,
    Lt,
    Rt,
    Menu,
    Dpad,
    /// The Xbox button: the Xbox sphere (.g-guide).
    Guide,
}

impl Btn {
    fn class(self) -> &'static str {
        match self {
            Btn::A => "g g-a",
            Btn::B => "g g-b",
            Btn::X => "g g-x",
            Btn::Y => "g g-y",
            Btn::Lb | Btn::Rb | Btn::Lt | Btn::Rt => "g g-pill",
            Btn::Menu | Btn::Dpad => "g g-ico",
            Btn::Guide => "g g-guide",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Btn::A => "A",
            Btn::B => "B",
            Btn::X => "X",
            Btn::Y => "Y",
            Btn::Lb => "LB",
            Btn::Rb => "RB",
            Btn::Lt => "LT",
            Btn::Rt => "RT",
            Btn::Menu | Btn::Dpad | Btn::Guide => "",
        }
    }
}

/// .g: a round glyph, monochrome, as a console draws its own hints; .g-pill
/// is wider for two letters.
pub fn g_css(b: Btn) -> Css {
    let css = css()
        .grid()
        .place_center()
        .rigid()
        .min_w(H_XS)
        .h(H_XS)
        .r(R_PILL)
        .bg(SURFACE_3)
        .fs(T_XS)
        .fw(700.0)
        .lh(1.0)
        .color(TEXT);
    if matches!(b, Btn::Lb | Btn::Rb | Btn::Lt | Btn::Rt) { css.pad(0.0, S3) } else { css }
}

/// A glyph in its own style (g_css, changed where it sits).
pub fn btn_as(t: &mut Tree, b: Btn, css: Css) {
    if t.playstation {
        let icon = match b {
            Btn::A => Some("psCross"),
            Btn::B => Some("psCircle"),
            Btn::X => Some("psSquare"),
            Btn::Y => Some("psTriangle"),
            _ => None,
        };
        if let Some(icon) = icon {
            t.el(b.class(), css, |t| t.icon("", css_none(), icon, I_S));
            return;
        }
        if b == Btn::Guide {
            t.text("g g-guide", css.pad(0.0, S2), "PS");
            return;
        }
    }
    if t.handheld || t.playstation {
        let label = match b {
            Btn::Lb => Some("L1"), Btn::Rb => Some("R1"),
            Btn::Lt => Some("L2"), Btn::Rt => Some("R2"),
            _ => None,
        };
        if let Some(label) = label {
            t.text("g g-pill", css.pad(0.0, S3), label);
            return;
        }
        if b == Btn::Guide {
            t.el("g g-handheld-menu", css.bg(SURFACE_2).border(3.0, TEXT).rel(), |t| {
                for (x, y) in [(0.5, 0.3), (0.32, 0.62), (0.68, 0.62)] {
                    let dot = crate::ui::css().abs().left_pct(x).top_pct(y).translate_own(-0.5, -0.5);
                    t.leaf("", dot.size(4.0, 4.0).r(R_PILL).bg(TEXT));
                }
            });
            return;
        }
    }
    match b {
        Btn::Menu => t.el(b.class(), css, |t| t.icon("", css_none(), "menu", I_S)),
        Btn::Dpad => t.el(b.class(), css, |t| t.icon("", css_none(), "dpad", I_S)),
        Btn::Guide => t.el(b.class(), css, |t| t.icon("", css_none(), "xbox", I_S)),
        _ => t.text(b.class(), css, b.label()),
    }
}

pub fn btn(t: &mut Tree, b: Btn) {
    btn_as(t, b, g_css(b));
}

/// An svg in the mockup: nothing of its own but its size.
fn css_none() -> Css {
    css()
}

/// .hint: glyphs and what they do; glyphs side by side sit 8 apart.
pub fn hint(t: &mut Tree, glyphs: &[Btn], label: &str) {
    hint_as(t, hint_css(), glyphs, label);
}

pub fn hint_css() -> Css {
    css().flex().center().gap(S3).nowrap()
}

/// A hint in its own style (hint_css, changed where it sits).
pub fn hint_as(t: &mut Tree, style: Css, glyphs: &[Btn], label: &str) {
    t.el("hint", style, |t| {
        for (i, &b) in glyphs.iter().enumerate() {
            btn_as(t, b, if i > 0 { g_css(b).ml(-S1) } else { g_css(b) });
        }
        t.text("", css(), tr(label));
    });
}

/// A pill's or a tile's tone: neutral, orange for what needs attention, red
/// for what failed or cannot be undone.
#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    None,
    Accent,
    Danger,
}

/// .pill: a status, category or short label, with an icon before it maybe.
/// small: .pill-sm, the one that sits on art and inside cards.
pub fn pill(t: &mut Tree, label: &str, tone: Tone, icon: Option<&str>, small: bool, extra: &str) {
    let class = format!(
        "pill{}{}{}",
        match tone {
            Tone::Accent => " tone-accent",
            Tone::Danger => " tone-danger",
            Tone::None => "",
        },
        if small { " pill-sm" } else { "" },
        if extra.is_empty() { String::new() } else { format!(" {extra}") }
    );
    let mut style = pill_css(small, icon.is_some());
    match tone {
        Tone::Accent => style = style.bg(SURFACE_3).color(ACCENT),
        Tone::Danger => style = style.bg(SURFACE_3).color(DANGER),
        Tone::None => {}
    }
    t.el(&class, style, |t| {
        if let Some(icon) = icon {
            t.icon("", css(), icon, I_S);
        }
        t.anon(label);
    });
}

pub fn pill_css(small: bool, icon: bool) -> Css {
    let (h, x) = if small { (H_XS, S4) } else { (H_S, S5) };
    let left = match (small, icon) {
        (_, false) => x,
        (true, true) => S3,
        (false, true) => S4,
    };
    css()
        .flex()
        .center()
        .gap(S2)
        .h(h)
        .pad4(0.0, x, 0.0, left)
        .r(R_PILL)
        .bg(SURFACE_2)
        .fs(T_XS)
        .fw(600.0)
        .lh(1.0)
        .nowrap()
        .color(TEXT)
}

/// .chip: the console's pill on art, on a dark veil.
pub fn chip_css() -> Css {
    pill_css(true, false).bg(Rgba::hex(0x0a0a0c).alpha(0xd0 as f32 / 255.0)).fw(700.0)
}

/// The console's chip (style: chip_css placed) with its mark in it, the chip as wide as the mark (chipMark).
/// Narrower than its size where only max_w is left, the mark keeps its shape.
pub fn chip_mark(t: &mut Tree, style: Css, sys: &str, max_w: f32) {
    let (w, h) = crate::model::mark(sys);
    let (w, h) = if w > max_w { (max_w, h * max_w / w) } else { (w, h) };
    let shrink = Some((w.round() as u32, h.round() as u32));
    let picture = Picture { path: format!("console-marks/{sys}.webp"), fit: Fit::Fill, shrink };
    t.el("pill chip", style, |t| t.picture("chip-mark", css().rigid().size(w, h), picture));
}

/// .cover-sys: a drawn cover's console, its mark faded as the cover's text is (style: the cover's sys style),
/// or `text` there where the cover says something else (Kronika gracza's time).
pub fn cover_sys(t: &mut Tree, style: Css, sys: &str, text: Option<&str>) {
    if let Some(text) = text {
        return t.text("cover-sys", style, text);
    }
    let (w, h) = crate::model::mark(sys);
    let shrink = Some((w as u32, h as u32));
    let picture = Picture { path: format!("console-marks/{sys}.webp"), fit: Fit::Fill, shrink };
    let mark = css().rigid().size(w, h).opacity(0xc8 as f32 / 255.0);
    // Hidden with its box under box art, as visibility is inherited.
    let mark = if style.hidden { mark.hidden() } else { mark };
    t.el("cover-sys", style, |t| t.picture("cover-mark", mark, picture));
}

/// .h-xl, .h-l, .h-m: headings.
pub fn h_xl() -> Css {
    css().fs(T_XL).fw(700.0).lh(1.02).ls(-0.025)
}

pub fn h_l() -> Css {
    css().fs(T_L).fw(700.0).lh(1.1).ls(-0.015)
}

pub fn h_m() -> Css {
    css().fs(T_M).fw(700.0).lh(1.15)
}

/// .lead: the line under a heading.
pub fn lead() -> Css {
    css().mt(S5).max_w(MEASURE).color(TEXT_2)
}

/// An illustration (the mockup's illo()): a one-colour line drawing on a
/// transparent background, 3:2, contained in its box; 720 wide unless the
/// style says otherwise.
pub fn illo(t: &mut Tree, class: &str, style: Css, name: &str) {
    let style = if t.handheld { style.max_w(560.0) } else { style };
    t.el(&format!("illo{}", if class.is_empty() { String::new() } else { format!(" {class}") }), style.rel().aspect(1.5), |t| {
        let picture = Picture { path: format!("illo/{name}.webp"), fit: Fit::Contain, shrink: Some((720, 480)) };
        t.picture("", css().w_full().h_full(), picture);
    });
}

/// The brand: the Piksel mark and the word; large (.brand-lg) on the boot
/// screen.
pub fn brand(t: &mut Tree) {
    t.el("brand", css().flex().center().gap(S3).fs(T_M).fw(800.0).ls(-0.02), |t| {
        t.icon("", css().color(ACCENT), "logo", 44);
        t.text("", css(), "sol");
    });
}

pub fn brand_lg(t: &mut Tree) {
    t.el("brand brand-lg", css().flex().center().gap(S6).fs(T_XL).fw(800.0).ls(-0.02), |t| {
        t.icon("", css().color(ACCENT), "logo", 112);
        t.text("", css(), "sol");
    });
}

/// .ic: an icon on a rounded tile; .ic-lg the large one. tone: accent for
/// what needs attention.
pub fn ic(t: &mut Tree, icon: &str, tone: Tone, large: bool, extra: Css) {
    let (size, r, glyph) = if large { (128.0, 28.0, I_XL) } else { (H_M, R_CONTROL, I_M) };
    let (bg, color, toned) = match tone {
        Tone::Accent => (SURFACE_3, ACCENT, " tone-accent"),
        Tone::Danger => (SURFACE_3, DANGER, " tone-danger"),
        Tone::None => (SURFACE_2, TEXT, ""),
    };
    let class = format!("ic{toned}{}", if large { " ic-lg" } else { "" });
    let tile = css().rigid().grid().place_center().size(size, size).r(r).bg(bg).color(color);
    t.el(&class, merge(tile, extra), |t| t.icon("", css(), icon, glyph));
}

/// The margins, position and maximum width of one style on another, as a
/// rule for where a box sits adds them to the box's own.
pub fn merge(mut base: Css, extra: Css) -> Css {
    let defaults = css().layout;
    if extra.layout.position != defaults.position {
        base.layout.position = extra.layout.position;
    }
    if extra.layout.max_size.width != defaults.max_size.width {
        base.layout.max_size.width = extra.layout.max_size.width;
    }
    let d = defaults.margin;
    let m = extra.layout.margin;
    for (b, e, dv) in [
        (&mut base.layout.margin.top, m.top, d.top),
        (&mut base.layout.margin.right, m.right, d.right),
        (&mut base.layout.margin.bottom, m.bottom, d.bottom),
        (&mut base.layout.margin.left, m.left, d.left),
    ] {
        if e != dv {
            *b = e;
        }
    }
    base
}

/// A loading bar: a thin white fill on a faint track, as on Apple devices,
/// filled to a share (0 to 1).
pub fn loadbar(t: &mut Tree, extra: Css, share: f32) {
    loadbar_w(t, extra, share, 420.0);
}

/// A loading bar of another width (in .split-panel, 560).
pub fn loadbar_w(t: &mut Tree, extra: Css, share: f32, w: f32) {
    let track = css().w(w).h(8.0).r(R_PILL).bg(Rgba::hex(0xffffff).alpha(0x2e as f32 / 255.0)).clip();
    t.el("loadbar", merge(track, extra), |t| {
        t.leaf("", css().w(w * share.clamp(0.0, 1.0)).h_full().r(R_PILL).bg(TEXT));
    });
}

/// Dots: the setup's progress, or the "searching" indicator (one lit).
pub fn dots(t: &mut Tree, class: &str, n: usize, lit: usize, done: usize, extra: Css) {
    t.el(class, merge(css().flex().center().gap(S2), extra), |t| {
        for i in 0..n {
            let (w, c) = if i == lit { (40.0, TEXT) } else if i < done { (12.0, TEXT_3) } else { (12.0, LINE) };
            t.leaf(if i == lit { "on" } else if i < done { "done" } else { "" }, css().size(w, 12.0).r(R_PILL).bg(c));
        }
    });
}

/// A grouped list of choices (opts in makieta.js): one surface, hairlines
/// between rows; the row in focus turns white and grows a little.
pub fn opts(t: &mut Tree, extra: Css, rows: &[(&str, &str, Option<(&str, Tone)>)], focus: usize) {
    opts_on(t, extra, rows, focus, SURFACE);
}

/// The same list on a surface of another colour (in a modal, the background's).
pub fn opts_on(t: &mut Tree, extra: Css, rows: &[(&str, &str, Option<(&str, Tone)>)], focus: usize, surface: Rgba) {
    t.el("opts group", merge(css().grid().pad(S2, S2).r(R_PANEL).bg(surface), extra), |t| {
        for (i, &(title, sub, icon)) in rows.iter().enumerate() {
            let on = i == focus;
            let mut row = css().rel().flex().center().gap(S5).min_h(H_2XL).pad(S2, S5).r(R_CONTROL).fs(T_S);
            row = row.motion(Motion::Grow(format!("o{i}")));
            if on {
                row = row.bg(TEXT).color(ON_TONE).scale(1.02);
            }
            t.el(if on { "row is-focus" } else { "row" }, row, |t| {
                // The hairline above every row but the first, gone around the focused one.
                if i > 0 && !on && i != focus + 1 {
                    t.leaf("", css().abs().left(S5).right(S5).top(-1.0).h(2.0).bg(HAIR));
                }
                if let Some((icon, tone)) = icon {
                    ic(t, icon, tone, false, css());
                }
                t.el("row-t", css().grow(1.0).shrinks().grid().gap(S1), |t| {
                    t.text("", css().ellipsis().fs(T_M).fw(700.0).lh(1.2), title);
                    if !sub.is_empty() {
                        t.text("", css().fs(T_XS).color(if on { ON_FOCUS_2 } else { TEXT_2 }), sub);
                    }
                });
            });
        }
    });
}

/// Secondary text on a focused (white) row: ink at 69%.
pub const ON_FOCUS_2: Rgba = Rgba::hex(0x0a0a0c).alpha(0xb0 as f32 / 255.0);

/// Numbered steps.
pub fn steps(t: &mut Tree, list: &[&str]) {
    t.el("steps", css().grid().gap(S5).mt(S7), |t| {
        for (i, step) in list.iter().enumerate() {
            let li = css().grid().cols(vec![taffy::prelude::length(H_M), taffy::prelude::fr(1.0)]).gap(S5);
            t.el("", li.items(AlignItems::START).fs(T_S), |t| {
                let n = css().grid().place_center().size(H_M, H_M).r(R_PILL).bg(SURFACE_2).fw(700.0);
                t.text("step-n", n, &(i + 1).to_string());
                t.text("", css().pad4(S2, 0.0, 0.0, 0.0), step);
            });
        }
    });
}

/// .tip and .warnbox: a note on a surface with a toned icon tile.
pub fn tip(t: &mut Tree, class: &str, icon: &str, tone: Tone, text: &[(&str, Option<FontPatch>)], extra: Css) {
    tip_as(t, class, icon, tone, text, merge(tip_css(class), extra));
}

/// A note in its own style (tip_css, changed where it sits).
pub fn tip_as(t: &mut Tree, class: &str, icon: &str, tone: Tone, text: &[(&str, Option<FontPatch>)], style: Css) {
    t.el(class, style, |t| {
        ic(t, icon, tone, false, css());
        t.rich("", css(), text);
    });
}

pub fn tip_css(class: &str) -> Css {
    let warn = class == "warnbox";
    css()
        .flex()
        .gap(S5)
        .center()
        .mt(S7)
        .max_w(if warn { MEASURE_L } else { MEASURE })
        .pad4(S4, S6, S4, S4)
        .r(R_PANEL)
        .bg(SURFACE)
        .fs(T_XS)
        .color(if warn { TEXT } else { TEXT_2 })
}

/// Bold, as <b> is (in .tip, in the text colour).
pub fn bold() -> Option<FontPatch> {
    Some(FontPatch { weight: Some(700.0), color: Some(TEXT), ..FontPatch::default() })
}

/// .foot: a small note at the bottom of a step.
pub fn foot(t: &mut Tree, text: &str) {
    t.text("foot", css().mt(S6).max_w(MEASURE_L).fs(T_XS).color(TEXT_3), text);
}

/// The status pill: the radios, then the pad and its battery as glyphs, no
/// numbers and no clock (the board has no RTC). The glyphs are lightly tinted
/// by their state (Wi-Fi up in green, Bluetooth blue, a battery by its charge,
/// the owner, 2026-11-04), what is off in grey; what needs attention (no pad,
/// a low battery) keeps the accent. Notifications grow out of it.
pub fn status(t: &mut Tree, s: &State, extra: Css) {
    if !s.paired {
        return;
    }
    let pill = css()
        .flex()
        .center()
        .gap(S3)
        .h(H_L)
        .pad4(0.0, S4, 0.0, S5)
        .r(R_PILL)
        .bg(VEIL)
        .fs(T_XS)
        .fw(600.0)
        .color(TEXT_2);
    t.el("status", extra_into(pill, extra), |t| {
        let radio = |on: Option<Rgba>| css().flex().color(on.unwrap_or(TEXT_3));
        // The console's is its link (sold wifi status); the mockup's radio is on while it fetches.
        let wifi = if s.net { s.wifi_ip.is_some() } else { s.wifi };
        t.el(if wifi { "st-radio" } else { "st-radio is-off" }, radio(wifi.then_some(ST_GOOD)), |t| {
            t.icon("", css(), if wifi { "wifi" } else { "wifiOff" }, I_M);
        });
        t.el("st-radio", radio(Some(ST_BT)), |t| t.icon("", css(), "bt", I_M));
        t.leaf("st-sep", css().size(2.0, 24.0).ml(S1).mr(S1).r(1.0).bg(LINE));
        // A handheld's: its players once Bluetooth pads join its own, and its own battery.
        if s.handheld {
            if s.pads > 1 {
                t.icon("", css(), "padLine", I_L);
                t.text("", css(), &s.pads.to_string());
            }
            if let Some(b) = s.cell {
                let low = b.percent <= 15 && !b.charging;
                let level = if low { 0 } else { u32::from(b.percent).div_ceil(25).clamp(1, 4) };
                t.text("st-pct", css().color(if low { ACCENT } else { TEXT_2 }), &format!("{} %", b.percent));
                let bat = css().flex().size(I_L as f32, I_L as f32).color(charge_tint(b.percent, b.charging));
                t.el(if low { "bat is-low" } else { "bat" }, bat, |t| t.icon("", css(), &format!("bat{level}"), I_L));
                if b.charging {
                    t.el("st-charge", css().flex().ml(-S2).color(TEXT), |t| t.icon("", css(), "bolt", I_S));
                }
            }
        } else if !s.pad_on {
            t.el("st-warn", css().flex().center().gap(S2).color(ACCENT), |t| {
                t.icon("", css(), "padOff", I_L);
                t.anon("Brak pada");
            });
        } else {
            t.icon("", css(), "padLine", I_L);
            t.text("", css(), &s.pads.max(1).to_string());
            // No glyph for a charge the pad does not tell.
            if let Some(battery) = s.battery {
                let level = if battery <= 15 { 0 } else { (u32::from(battery)).div_ceil(25).min(4) };
                let bat = css().flex().size(I_L as f32, I_L as f32).color(charge_tint(battery, false));
                t.el(if level == 0 { "bat is-low" } else { "bat" }, bat, |t| {
                    t.icon("", css(), &format!("bat{level}"), I_L);
                });
            }
        }
        // Whose it is, on Start, with two profiles or more.
        let on_start = s.screen == crate::model::Screen::Home && s.profiles.len() > 1;
        if let Some(profile) = s.profiles.iter().find(|p| p.id == s.user).filter(|_| on_start) {
            t.leaf("st-sep", css().size(2.0, 24.0).ml(S1).mr(S1).r(1.0).bg(LINE));
            t.text("st-user", css().max_w(280.0).ellipsis(), &crate::users::display_name(profile));
        }
        if let Some((h, m)) = crate::model::local_time() {
            t.leaf("st-sep", css().size(2.0, 24.0).ml(S1).mr(S1).r(1.0).bg(LINE));
            t.text("st-time", css().tnum().color(TEXT_2), &format!("{h:02}:{m:02}"));
        }
    });
}

/// A battery glyph's tint by its charge: green while charging or above a third, amber running
/// down, the accent when low (15 % and under, as the warnings go).
fn charge_tint(percent: u8, charging: bool) -> Rgba {
    match percent {
        _ if charging => ST_GOOD,
        0..=15 => ACCENT,
        16..=35 => ST_LOW,
        _ => ST_GOOD,
    }
}

/// A style with a few properties of another on top (margin-left: auto and
/// the like, from the rule for where it sits).
fn extra_into(mut base: Css, extra: Css) -> Css {
    let d = css().layout;
    let l = &extra.layout;
    if l.margin != d.margin {
        base.layout.margin = l.margin;
    }
    base
}

/// The sections' top bar: the brand, the tabs between the bumpers, the
/// status pill at the right.
pub fn topbar(t: &mut Tree, s: &State) {
    let bar = css().abs().left(SAFE_X).right(SAFE_X).top(SAFE_Y).h(H_L).flex().center().gap(S7);
    t.el("topbar", bar, |t| {
        brand(t);
        let tabs = css().flex().center().gap(S1).h(H_L).pad(0.0, S2).r(R_PILL).bg(VEIL);
        t.el(if s.tabs_focus { "tabs is-focus" } else { "tabs" }, tabs, |t| {
            let bumper = |b: Btn| g_css(b).ml(S2).mr(S2).color(TEXT_3);
            let bumper = |b: Btn| Css { bg: None, ..bumper(b) };
            btn_as(t, Btn::Lb, bumper(Btn::Lb));
            for (screen, label) in TABS {
                let on = screen == s.screen;
                let mut tab = css().grid().place_center().h(H_S).pad(0.0, S5).r(R_PILL).fs(T_S).fw(600.0).color(TEXT_2);
                if on {
                    tab = if s.tabs_focus { tab.bg(TEXT).color(ON_TONE) } else { tab.bg(VEIL_ON).color(TEXT) };
                }
                t.text(if on { "tab is-on" } else { "tab" }, tab, tr(label));
            }
            btn_as(t, Btn::Rb, bumper(Btn::Rb));
        });
        status(t, s, css().ml_auto());
    });
}

/// What a console card shows: a console or another library entry.
pub struct Con<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub epic: &'a str,
    pub hue: u32,
    pub games: usize,
}

/// A console card (conCard): the epic name over the platform art, the
/// official name and the number of games below; small (.con-sm) in the
/// library's rail.
pub fn con_card(t: &mut Tree, e: &Con, sys: Option<&System>, key: &str, focus: bool, small: bool) {
    let mut card = css().rigid().w(if small { 336.0 } else { 400.0 }).r(R_PANEL).clip().bg(SURFACE).covers();
    card = card.motion(Motion::Grow(key.to_owned()));
    if focus {
        card = card.outline(4.0, 4.0, FOCUS).scale(1.03);
    }
    let class = format!("con{}{}", if small { " con-sm" } else { "" }, if focus { " is-focus" } else { "" });
    t.el(&class, card, |t| {
        let hue = Rgba::hex(e.hue);
        let art = css().rel().aspect(16.0 / 9.0).clip().gradient(135.0, hue, hue.mix(BLACK, 0.55));
        t.el("con-art", art, |t| {
            let (right, top, w, inset, size) =
                if small { (-16.0, -12.0, 246.0f32, S4, T_S) } else { (-18.0, -14.0, 292.0, S5, T_M) };
            if e.id == "all" {
                // Every game: the consoles' logos above the epic name, inside the card.
                let (card_w, bottom) = if small { (336.0, 60.0) } else { (400.0, 72.0) };
                let box_ = (card_w - 2.0 * inset, card_w * 9.0 / 16.0 - S4 - bottom);
                logo_wall(t, css().abs().left(inset).top(S4), box_, (S3, S2));
            } else if e.id == "time" {
                // Play time: the covers of the games played most (coverWall).
                let bottom = if small { 60.0 } else { 72.0 };
                let wall = css().abs().left(inset).right(inset).top(S4).bottom(bottom);
                crate::screens::library::cover_wall(t, wall, 66.0, S2);
            } else {
                let shrink = Some((w as u32, (w / 1.5).round() as u32));
                let picture = Picture { path: format!("platforms/{}.webp", e.id), fit: Fit::Fill, shrink };
                t.picture("con-img", css().abs().right(right).top(top).w(w).aspect(1.5), picture);
            }
            let epic = css().abs().left(inset).right(inset).bottom(S4).fs(size).fw(800.0).lh(1.02).ls(-0.01);
            t.text("con-epic", epic, tr(e.epic));
        });
        t.el("con-foot", css().grid().gap(S1).pad(S4, if small { S4 } else { S5 }), |t| {
            t.text("con-name", css().ellipsis().fs(T_S).fw(600.0), tr(e.name));
            t.el("con-n", css().flex().center().gap(S3).h(H_XS).fs(T_XS).color(TEXT_2), |t| {
                t.anon(&gier(e.games));
                sys_tag(t, sys);
            });
        });
    });
}

/// A console's logo (logo in makieta.js): the brand's own, in its colours,
/// whole inside its w x h box.
pub fn logo(t: &mut Tree, class: &str, style: Css, id: &str, w: f32, h: f32) {
    let shrink = Some((w.round() as u32, h.round() as u32));
    let picture = Picture { path: format!("console-logos/{id}.webp"), fit: Fit::Contain, shrink };
    t.picture(&format!("logo{}", if class.is_empty() { String::new() } else { format!(" {class}") }), style.w(w).h(h), picture);
}

/// The consoles with games as a wall of their logos in a w x h box
/// (logoWall): one alone, two columns up to four, then three, gx and gy
/// apart; a short last row centred. It changes as consoles come and go.
pub fn logo_wall(t: &mut Tree, style: Css, (w, h): (f32, f32), (gx, gy): (f32, f32)) {
    let cons = crate::model::shown_systems();
    let cols = match cons.len() {
        0 | 1 => 1,
        2..=4 => 2,
        _ => 3,
    };
    let rows = cons.len().div_ceil(cols).max(1);
    let (lw, lh) = ((w - (cols - 1) as f32 * gx) / cols as f32, (h - (rows - 1) as f32 * gy) / rows as f32);
    let wall = style.w(w).h(h).flex().wrap().justify(JustifyContent::CENTER).align_content(AlignContent::CENTER).gap2(gy, gx);
    t.el("logo-wall", wall, |t| {
        for sys in &cons {
            logo(t, "", css(), sys.id, lw, lh);
        }
    });
}

/// A console's warning, as a small pill (sysTag).
pub fn sys_tag(t: &mut Tree, sys: Option<&System>) {
    let Some(sys) = sys else { return };
    if sys.partial && (!t.handheld || matches!(sys.id, "gamecube" | "dc" | "ps2" | "xbox")) {
        pill(t, tr("część gier"), Tone::None, None, true, "");
    }
}

/// A large cover without the console's chip (on a game's page, loading): the
/// box art, whole, on the surface; the drawn cover's text under it, hidden.
pub fn cover_lg(t: &mut Tree, sys: &str, title: &str, img: &str, shrink: (u32, u32)) {
    let system = crate::model::system_by_id(sys);
    let look = crate::model::hash_of(title) % 3;
    // A game read from the card has no box art yet: its drawn cover shows.
    let drawn = img.is_empty();
    let class = format!("cover cv-{look} cover-lg{}", if drawn { "" } else { " is-real" });
    let white = Rgba::hex(0xffffff);
    let real = css().fill().col().justify(JustifyContent::SPACE_BETWEEN).gap(S2).clip().r(R_PANEL).color(white);
    let hue = Rgba::hex(system.hue);
    let real = if drawn { real.pad(S6, S6).gradient(160.0, hue, hue.mix(BLACK, 0.7)) } else { real.bg(SURFACE) };
    t.el(&class, real, |t| {
        let faded = Rgba::hex(0xffffff).alpha(0xc8 as f32 / 255.0);
        let sys_css = css().rel().fs(T_XS).fw(800.0).ls(0.08).color(faded);
        let name = css().rel().fs(T_M).fw(800.0).lh(1.04).ls(-0.01);
        let (sys_css, name) = if drawn { (sys_css, name) } else { (sys_css.hidden(), name.hidden()) };
        if look == 1 {
            t.text("cover-title", name.fs(T_S).ls(0.16).upper(), title);
            cover_sys(t, sys_css, sys, None);
        } else {
            cover_sys(t, sys_css, sys, None);
            t.text("cover-title", name, title);
        }
        if !drawn {
            let picture = Picture { path: crate::model::boxart(img), fit: Fit::Contain, shrink: Some(shrink) };
            t.picture("", css().fill(), picture);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A battery's glyph by its charge: green while charging or above a third, amber running
    /// down, the accent from 15 % (the warnings' first) down.
    #[test]
    fn battery_tints_follow_the_charge() {
        let tints = [(100, false), (36, false), (35, false), (16, false), (15, false), (3, false), (3, true)]
            .map(|(p, c)| charge_tint(p, c));
        assert_eq!(tints, [ST_GOOD, ST_GOOD, ST_LOW, ST_LOW, ACCENT, ACCENT, ST_GOOD]);
    }
}
