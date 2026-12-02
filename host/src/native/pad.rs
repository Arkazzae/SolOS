//! The pad as Horizon's control socket takes it: a line for each button that went down or up and for each
//! stick that moved (`pad south down`, `pad stick left 0.50 -0.25`). Pure, so a test can check it with
//! no game, no socket and no pad.

/// Horizon's buttons by their names in `horizon-ctl pad`; bit `i` of `Pad::buttons` is `NAMES[i]`.
pub const NAMES: [&str; 14] =
    ["south", "east", "west", "north", "lb", "rb", "lt", "rt", "select", "start", "up", "down", "left", "right"];

/// What one player holds: buttons, and each stick in hundredths of its travel, right and up positive
/// (Horizon's way; the pads' own y is positive down).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pad {
    pub buttons: u16,
    pub left: [i8; 2],
    pub right: [i8; 2],
}

/// A stick axis, -1 to 1, in hundredths: a hundredth is below what a thumb tells apart, and the
/// game gets a line only when a hundredth changes, not for every tick of noise.
fn hundredths(v: f32) -> i8 {
    (v.clamp(-1.0, 1.0) * 100.0).round() as i8
}

impl Pad {
    /// `buttons` by `NAMES`; sticks as `solui::input::Input::sticks` has them (right and down positive).
    pub fn new(buttons: u16, left: (f32, f32), right: (f32, f32)) -> Pad {
        let stick = |(x, y): (f32, f32)| [hundredths(x), -hundredths(y)];
        Pad { buttons, left: stick(left), right: stick(right) }
    }
}

/// A stick axis in hundredths as a number: always two decimals, no `-0.00`.
fn axis(h: i8) -> String {
    format!("{}{}.{:02}", if h < 0 { "-" } else { "" }, h.unsigned_abs() / 100, h.unsigned_abs() % 100)
}

/// The lines that turn `prev` into `next`: buttons in `NAMES` order, then the left stick, then the right.
pub fn lines(prev: &Pad, next: &Pad) -> Vec<String> {
    let mut out = Vec::new();
    let changed = prev.buttons ^ next.buttons;
    for (bit, name) in NAMES.iter().enumerate() {
        if changed >> bit & 1 != 0 {
            out.push(format!("pad {name} {}", if next.buttons >> bit & 1 != 0 { "down" } else { "up" }));
        }
    }
    for (side, was, now) in [("left", prev.left, next.left), ("right", prev.right, next.right)] {
        if was != now {
            out.push(format!("pad stick {side} {} {}", axis(now[0]), axis(now[1])));
        }
    }
    out
}

/// Every button up and both sticks centred: what the game is left with when Sol stops listening.
pub fn release() -> &'static str {
    "pad release"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bit(name: &str) -> u16 {
        1 << NAMES.iter().position(|n| *n == name).unwrap()
    }

    #[test]
    fn nothing_changed_says_nothing() {
        let pad = Pad::new(bit("south") | bit("up"), (0.5, -0.25), (0.0, 1.0));
        assert!(lines(&pad, &pad).is_empty());
        assert!(lines(&Pad::default(), &Pad::default()).is_empty());
    }

    #[test]
    fn a_button_goes_down_and_up() {
        let down = Pad::new(bit("south"), (0.0, 0.0), (0.0, 0.0));
        assert_eq!(lines(&Pad::default(), &down), ["pad south down"]);
        assert_eq!(lines(&down, &Pad::default()), ["pad south up"]);
    }

    #[test]
    fn several_buttons_in_one_tick_keep_their_order() {
        let next = Pad::new(bit("rt") | bit("north") | bit("right"), (0.0, 0.0), (0.0, 0.0));
        let prev = Pad::new(bit("north"), (0.0, 0.0), (0.0, 0.0));
        // North stays down: only the two that changed.
        assert_eq!(lines(&prev, &next), ["pad rt down", "pad right down"]);
        let swapped = Pad::new(bit("lb"), (0.0, 0.0), (0.0, 0.0));
        assert_eq!(lines(&next, &swapped), ["pad north up", "pad lb down", "pad rt up", "pad right up"]);
    }

    #[test]
    fn the_stick_is_up_positive_in_hundredths() {
        // The pad's y is positive down: pushed up is -1 there and 1 for the game.
        let up = Pad::new(0, (0.0, -1.0), (0.0, 0.0));
        assert_eq!(lines(&Pad::default(), &up), ["pad stick left 0.00 1.00"]);
        let down_right = Pad::new(0, (0.5, 0.25), (0.0, 0.0));
        assert_eq!(lines(&Pad::default(), &down_right), ["pad stick left 0.50 -0.25"]);
        let look = Pad::new(0, (0.0, 0.0), (-0.07, 0.0));
        assert_eq!(lines(&Pad::default(), &look), ["pad stick right -0.07 0.00"]);
    }

    #[test]
    fn a_stick_moved_by_less_than_a_hundredth_is_not_news() {
        let a = Pad::new(0, (0.501, 0.0), (0.0, 0.0));
        let b = Pad::new(0, (0.504, 0.0), (0.0, 0.0));
        assert!(lines(&a, &b).is_empty());
        let c = Pad::new(0, (0.52, 0.0), (0.0, 0.0));
        assert_eq!(lines(&b, &c), ["pad stick left 0.52 0.00"]);
    }

    #[test]
    fn a_stick_past_its_travel_is_held_at_one() {
        let far = Pad::new(0, (3.0, -3.0), (-9.0, 9.0));
        assert_eq!(lines(&Pad::default(), &far), ["pad stick left 1.00 1.00", "pad stick right -1.00 -1.00"]);
    }

    #[test]
    fn a_small_negative_axis_has_no_minus_zero() {
        assert_eq!(axis(0), "0.00");
        assert_eq!(axis(-1), "-0.01");
        assert_eq!(axis(-100), "-1.00");
        assert_eq!(axis(100), "1.00");
        // -0.004 rounds to 0, and 0 negated is still 0.
        let pad = Pad::new(0, (0.0, 0.004), (0.0, 0.0));
        assert_eq!(pad.left, [0, 0]);
    }

    #[test]
    fn both_sticks_and_buttons_in_one_tick() {
        let next = Pad::new(bit("east"), (1.0, 0.0), (0.0, -0.5));
        assert_eq!(lines(&Pad::default(), &next), ["pad east down", "pad stick left 1.00 0.00", "pad stick right 0.00 0.50"]);
    }
}
