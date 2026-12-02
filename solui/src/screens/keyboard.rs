//! The on-screen keyboard, after the Steam Deck's (the owner, 2026-11-04): a whole US QWERTY with
//! its number row, Shift for the next character and Caps Lock, arrows that move the cursor in the
//! text, and for a password a key that shows it. Its own keys and Shift reach every printable ASCII
//! character, so any Wi-Fi password can be typed. The pad's buttons do the common keys from
//! anywhere on it: X deletes, Y is a space, L1 and R1 move the cursor, L2 is Shift, R2 (and
//! Start) finishes. One editor for the Wi-Fi password (network.rs), the game search
//! (matching.rs) and a profile's name (settings.rs); its state is State's kb (model::Kb).

use crate::input::Action;
use crate::model::{Kb, tr};
use crate::screens::common::*;
use crate::ui::*;

/// A key: a character and its shifted one, or what it does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Key {
    Char(char, char),
    Back,
    Caps,
    Shift,
    Done,
    Left,
    Right,
    Space,
    Show,
}

/// A row: its keys and their widths, in keys.
type Row = &'static [(Key, f32)];

const fn c(base: char, shifted: char) -> (Key, f32) {
    (Key::Char(base, shifted), 1.0)
}

/// The rows above the bottom one; the widest are 15 keys.
const ROWS: [Row; 4] = [
    &[
        c('`', '~'), c('1', '!'), c('2', '@'), c('3', '#'), c('4', '$'), c('5', '%'), c('6', '^'), c('7', '&'),
        c('8', '*'), c('9', '('), c('0', ')'), c('-', '_'), c('=', '+'), (Key::Back, 2.0),
    ],
    &[
        c('q', 'Q'), c('w', 'W'), c('e', 'E'), c('r', 'R'), c('t', 'T'), c('y', 'Y'), c('u', 'U'), c('i', 'I'),
        c('o', 'O'), c('p', 'P'), c('[', '{'), c(']', '}'), c('\\', '|'),
    ],
    &[
        (Key::Caps, 1.5), c('a', 'A'), c('s', 'S'), c('d', 'D'), c('f', 'F'), c('g', 'G'), c('h', 'H'), c('j', 'J'),
        c('k', 'K'), c('l', 'L'), c(';', ':'), c('\'', '"'), (Key::Done, 2.5),
    ],
    &[
        (Key::Shift, 2.0), c('z', 'Z'), c('x', 'X'), c('c', 'C'), c('v', 'V'), c('b', 'B'), c('n', 'N'), c('m', 'M'),
        c(',', '<'), c('.', '>'), c('/', '?'), (Key::Shift, 2.0),
    ],
];
/// The bottom row: the cursor's arrows and the space, and for a password the key that shows it.
const BOTTOM_SECRET: Row = &[(Key::Left, 1.5), (Key::Right, 1.5), (Key::Space, 9.0), (Key::Show, 3.0)];
const BOTTOM: Row = &[(Key::Left, 1.5), (Key::Right, 1.5), (Key::Space, 12.0)];
const ALL_ROWS: usize = ROWS.len() + 1;
/// The widest row, in keys, which the others are centred under.
const WIDE: f32 = 15.0;
const GAP: f32 = S2;
/// From one key to the next.
const PITCH: f32 = H_XL + GAP;

fn row(i: usize, secret: bool) -> Row {
    match ROWS.get(i) {
        Some(row) => row,
        None if secret => BOTTOM_SECRET,
        None => BOTTOM,
    }
}

/// The keyboard's width, which the text field above it takes too.
pub fn width() -> f32 {
    WIDE * PITCH - GAP
}

/// A key's character as Caps Lock and Shift make it: a letter's case from both, a symbol's from
/// Shift alone, as on a real keyboard.
fn typed(kb: &Kb, base: char, shifted: char) -> char {
    let up = if base.is_ascii_alphabetic() { kb.caps != kb.shift } else { kb.shift };
    if up { shifted } else { base }
}

/// The text field: the text, a password in dots but for the character just typed (or all of it,
/// shown), and the caret at the cursor.
pub fn field(t: &mut Tree, kb: &Kb, text: &str, secret: bool) {
    let chars: Vec<char> = text.chars().collect();
    let cur = kb.cur.min(chars.len());
    let hidden = |i: usize| secret && !kb.show && !(kb.fresh && i + 1 == cur);
    let shown: Vec<char> = chars.iter().enumerate().map(|(i, &c)| if hidden(i) { '•' } else { c }).collect();
    let (before, after): (String, String) = (shown[..cur].iter().collect(), shown[cur..].iter().collect());
    let style = css().flex().center().w(width()).h(H_XL).mt(S6).mb(S7).pad(0.0, S6).clip();
    t.el("pass-field", style.r(R_CONTROL).bg(SURFACE).fs(T_M).ls(if secret && !kb.show { 0.12 } else { 0.0 }), |t| {
        if !before.is_empty() {
            t.anon(&before);
        }
        t.leaf("caret", css().size(3.0, 44.0).ml(S1).mr(S1).bg(TEXT));
        if !after.is_empty() {
            t.anon(&after);
        }
    });
}

/// The keys: the one in focus in white, Shift, Caps Lock and a password shown, while on, in the
/// accent; `done`, what the key that finishes says (Połącz, Szukaj).
pub fn keys(t: &mut Tree, kb: &Kb, done: &str, secret: bool) {
    t.el("kb", css().grid().gap(GAP), |t| {
        for i in 0..ALL_ROWS {
            t.el("kb-row", css().flex().justify(JustifyContent::CENTER).gap(GAP), |t| {
                for (j, &(k, w)) in row(i, secret).iter().enumerate() {
                    key(t, kb, k, w, i == kb.row && j == kb.col, done);
                }
            });
        }
    });
}

fn key(t: &mut Tree, kb: &Kb, k: Key, w: f32, focus: bool, done: &str) {
    let held = match k {
        Key::Shift => kb.shift,
        Key::Caps => kb.caps,
        Key::Show => kb.show,
        _ => false,
    };
    let mut style = css().grid().place_center().size(w * PITCH - GAP, H_XL).r(R_CONTROL).bg(SURFACE_2).fw(600.0);
    if !matches!(k, Key::Char(..)) {
        style = style.fs(T_XS).color(TEXT_2);
    }
    if focus {
        style = style.bg(TEXT).color(ON_TONE);
    }
    if held {
        style = style.color(ACCENT);
    }
    let class = format!("key{}{}", if focus { " is-focus" } else { "" }, if w > 1.0 { " key-wide" } else { "" });
    let icon = |t: &mut Tree, name: &str, size: u32| t.el(&class, style.clone(), |t| t.icon("", css(), name, size));
    match k {
        Key::Char(base, shifted) => t.text(&class, style, &typed(kb, base, shifted).to_string()),
        Key::Space => t.text(&class, style, tr("Spacja")),
        Key::Done => t.text(&class, style, tr(done)),
        Key::Back => icon(t, "backspace", I_M),
        Key::Shift => icon(t, "shift", I_M),
        Key::Caps => icon(t, "capsLock", I_M),
        Key::Left => icon(t, "triLeft", 24),
        Key::Right => icon(t, "triRight", 24),
        Key::Show => icon(t, if kb.show { "eyeOff" } else { "eye" }, I_M),
    }
}

/// The hints under the keyboard: the pad's buttons for the common keys.
pub fn hints(t: &mut Tree, done: &str) {
    hint(t, &[Btn::X], "Usuń");
    hint(t, &[Btn::Y], "Spacja");
    hint(t, &[Btn::Lb, Btn::Rb], "Kursor");
    hint(t, &[Btn::Lt], "Shift");
    hint(t, &[Btn::Rt], done);
    hint(t, &[Btn::B], "Wstecz");
}

/// What a press did with the text.
#[derive(Debug, PartialEq)]
pub enum Out {
    /// Typed, moved or held a key: the screen stays.
    Taken,
    /// The key that finishes, R2 or Start: the screen's own action.
    Done,
    /// B: back to where the keyboard was opened from.
    Back,
    /// Not the keyboard's.
    Ignored,
}

/// A press on the keyboard, editing `text` (a password, shown in dots, when `secret`).
pub fn input(kb: &mut Kb, text: &mut String, a: Action, secret: bool) -> Out {
    let n = text.chars().count();
    kb.cur = kb.cur.min(n);
    let fresh = std::mem::take(&mut kb.fresh);
    match a {
        Action::Left | Action::Right | Action::Up | Action::Down => step(kb, a, secret),
        Action::Accept => return press(kb, text, row(kb.row, secret)[kb.col].0),
        Action::X => back(kb, text),
        Action::Y => insert(kb, text, ' '),
        Action::PrevTab => kb.cur = kb.cur.saturating_sub(1),
        Action::NextTab => kb.cur = (kb.cur + 1).min(n),
        Action::PrevPage => kb.shift = !kb.shift,
        Action::NextPage | Action::Menu => return Out::Done,
        Action::Back => return Out::Back,
        _ => {
            kb.fresh = fresh;
            return Out::Ignored;
        }
    }
    Out::Taken
}

fn press(kb: &mut Kb, text: &mut String, k: Key) -> Out {
    match k {
        Key::Char(base, shifted) => {
            let c = typed(kb, base, shifted);
            kb.shift = false;
            insert(kb, text, c);
            kb.fresh = true;
        }
        Key::Space => insert(kb, text, ' '),
        Key::Back => back(kb, text),
        Key::Shift => kb.shift = !kb.shift,
        Key::Caps => kb.caps = !kb.caps,
        Key::Left => kb.cur = kb.cur.saturating_sub(1),
        Key::Right => kb.cur = (kb.cur + 1).min(text.chars().count()),
        Key::Show => kb.show = !kb.show,
        Key::Done => return Out::Done,
    }
    Out::Taken
}

/// The byte where character i starts (the end, past the last).
fn byte(text: &str, i: usize) -> usize {
    text.char_indices().nth(i).map_or(text.len(), |(b, _)| b)
}

fn insert(kb: &mut Kb, text: &mut String, c: char) {
    text.insert(byte(text, kb.cur), c);
    kb.cur += 1;
}

/// The character before the cursor deleted.
fn back(kb: &mut Kb, text: &mut String) {
    if kb.cur > 0 {
        kb.cur -= 1;
        text.remove(byte(text, kb.cur));
    }
}

/// A key's span across the keyboard, in keys from its left edge, its row centred.
fn span(i: usize, j: usize, secret: bool) -> (f32, f32) {
    let keys = row(i, secret);
    let left = (WIDE - keys.iter().map(|k| k.1).sum::<f32>()) / 2.0 + keys[..j].iter().map(|k| k.1).sum::<f32>();
    (left, left + keys[j].1)
}

/// The focus along its row, round its ends, or up and down to the key under the middle of the one
/// it leaves (the nearest, between two), so wide keys and shorter rows keep their place.
fn step(kb: &mut Kb, a: Action, secret: bool) {
    let n = row(kb.row, secret).len();
    let to = match a {
        Action::Left => return kb.col = (kb.col + n - 1) % n,
        Action::Right => return kb.col = (kb.col + 1) % n,
        Action::Up => kb.row.checked_sub(1),
        _ => (kb.row + 1 < ALL_ROWS).then_some(kb.row + 1),
    };
    let Some(to) = to else { return };
    let (l, r) = span(kb.row, kb.col, secret);
    let x = (l + r) / 2.0;
    let off = |j: usize| {
        let (l, r) = span(to, j, secret);
        (l - x).max(x - r).max(0.0)
    };
    kb.col = (0..row(to, secret).len()).min_by(|&p, &q| off(p).total_cmp(&off(q))).unwrap_or(0);
    kb.row = to;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Its keys and Shift type every printable ASCII character, and the space, so any Wi-Fi
    /// password can be typed.
    #[test]
    fn the_keyboard_types_every_printable_character() {
        let mut typed_all = std::collections::BTreeSet::from([' ']);
        for shift in [false, true] {
            let kb = Kb { shift, ..Kb::default() };
            for keys in ROWS {
                for &(k, _) in keys {
                    if let Key::Char(base, shifted) = k {
                        typed_all.insert(typed(&kb, base, shifted));
                    }
                }
            }
        }
        let missing: String = (' '..='~').filter(|c| !typed_all.contains(c)).collect();
        assert_eq!(missing, "");
    }

    /// Every row as wide as the keyboard or narrower, so all are centred under the widest.
    #[test]
    fn rows_fit_the_widest() {
        for i in 0..ALL_ROWS {
            for secret in [false, true] {
                let w: f32 = row(i, secret).iter().map(|k| k.1).sum();
                assert!(w <= WIDE, "row {i} is {w} keys");
            }
        }
        assert_eq!(BOTTOM.iter().map(|k| k.1).sum::<f32>(), WIDE);
        assert_eq!(BOTTOM_SECRET.iter().map(|k| k.1).sum::<f32>(), WIDE);
    }

    fn press_all(kb: &mut Kb, text: &mut String, actions: &[Action]) -> Vec<Out> {
        actions.iter().map(|&a| input(kb, text, a, true)).collect()
    }

    /// Typing goes in at the cursor, which L1 and R1 move, X deleting before it; Shift holds for
    /// one character, Caps Lock for the letters until it is pressed again, a symbol still Shift's.
    #[test]
    fn typing_at_the_cursor_with_shift_and_caps() {
        let (mut kb, mut text) = (Kb::default(), String::new());
        // q, then w with Shift (L2), then Caps Lock (row 2's first key) and a, then 1 under Caps.
        let a = Action::Accept;
        press_all(&mut kb, &mut text, &[a, Action::Right, Action::PrevPage, a]);
        assert_eq!((text.as_str(), kb.shift), ("qW", false), "Shift for one character");
        kb.row = 2;
        kb.col = 0;
        press_all(&mut kb, &mut text, &[a, Action::Right, a]);
        assert_eq!((text.as_str(), kb.caps), ("qWA", true));
        (kb.row, kb.col) = (0, 1);
        press_all(&mut kb, &mut text, &[a]);
        assert_eq!(text, "qWA1", "Caps Lock leaves the digits as they are");
        // The cursor back two (L1), a space typed there (Y), one deleted (X).
        press_all(&mut kb, &mut text, &[Action::PrevTab, Action::PrevTab, Action::Y]);
        assert_eq!((text.as_str(), kb.cur), ("qW A1", 3));
        press_all(&mut kb, &mut text, &[Action::X, Action::X]);
        assert_eq!((text.as_str(), kb.cur), ("qA1", 1));
        press_all(&mut kb, &mut text, &[Action::NextTab, Action::NextTab, Action::NextTab]);
        assert_eq!(kb.cur, 3, "R1 stops at the end");
        assert_eq!(press_all(&mut kb, &mut text, &[Action::NextPage, Action::Menu, Action::Back]), [Out::Done, Out::Done, Out::Back]);
        assert_eq!(input(&mut kb, &mut text, Action::Guide, true), Out::Ignored);
    }

    /// Up and down keep the focus over the same place: from ⌫ (two keys wide, at the right of the
    /// number row) down to \, from Shift on the left down to the cursor's left arrow, and from
    /// the space up to m, under its middle.
    #[test]
    fn up_and_down_keep_the_place() {
        let mut kb = Kb { row: 0, col: 13, ..Kb::default() };
        let mut text = String::new();
        input(&mut kb, &mut text, Action::Down, false);
        assert_eq!((kb.row, kb.col), (1, 12), "⌫ to \\");
        (kb.row, kb.col) = (3, 0);
        input(&mut kb, &mut text, Action::Down, false);
        assert_eq!((kb.row, kb.col), (4, 0), "Shift to ◂");
        kb.col = 2;
        input(&mut kb, &mut text, Action::Up, false);
        assert_eq!(row(kb.row, false)[kb.col].0, Key::Char('m', 'M'), "the space's middle is over m");
    }

    /// A password in dots shows only the character just typed, until the next press, or all of it
    /// with the key that shows it.
    #[test]
    fn a_password_shows_only_what_was_just_typed() {
        let (mut kb, mut text) = (Kb::default(), String::new());
        input(&mut kb, &mut text, Action::Accept, true);
        assert!(kb.fresh);
        input(&mut kb, &mut text, Action::Right, true);
        assert!(!kb.fresh, "moving hides it again");
        (kb.row, kb.col) = (4, 3);
        input(&mut kb, &mut text, Action::Accept, true);
        assert!(kb.show);
    }
}
