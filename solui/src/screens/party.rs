//! One window for adding pads on the TV. Each run of sold pairs one pad.
//! Wait for its input device before searching again, so a reconnecting pad
//! is not mistaken for one that needs to be paired anew.
use crate::input::{Action, PLAYERS};
use crate::model::{Modal, Party, State, tr, trf};
use crate::pads::{Heard, Pairing};
use crate::screens::{common::*, players};
use crate::ui::*;
use std::path::Path;

pub fn open(s: &mut State) {
    s.seating.clear();
    s.modal = Some(Modal::Party(Party::Searching));
}

fn connected(s: &State) -> usize {
    s.seats.iter().flatten().count()
}

pub fn poll(s: &State) -> bool {
    matches!(s.modal, Some(Modal::Party(status)) if status != Party::Offline) && connected(s) < PLAYERS
}

fn next(s: &mut State, mut status: Party, news: Vec<Heard>) -> Party {
    for line in news {
        status = match line {
            Heard::Found(_) => Party::Connecting,
            Heard::Paired(address) => {
                s.paired = true;
                s.paired_pad = Some(address.to_lowercase());
                return Party::Waiting(super::PAD_GRACE);
            }
            Heard::Failed(_) => Party::Retry,
            Heard::Searching => status,
            Heard::Ended => Party::Offline,
        };
    }
    status
}

pub fn discovery(s: &mut State, status: Party, pairing: &mut Option<Pairing>, sold: &Path, secs: f32) -> bool {
    let now = if connected(s) == PLAYERS {
        *pairing = None;
        Party::Searching
    } else if let Party::Waiting(left) = status {
        let ready = s.seats.iter().flatten().any(|pad| Some(&pad.id) == s.paired_pad.as_ref());
        if ready {
            Party::Searching
        } else if left <= secs {
            Party::Retry
        } else {
            Party::Waiting(left - secs)
        }
    } else if status == Party::Offline {
        return false;
    } else {
        let news = pairing.get_or_insert_with(|| Pairing::start(sold)).news();
        let now = next(s, status, news);
        if matches!(now, Party::Waiting(_) | Party::Offline) {
            *pairing = None;
        }
        now
    };
    s.modal = Some(Modal::Party(now));
    std::mem::discriminant(&status) != std::mem::discriminant(&now)
}

/// The order on screen is the order to save. Pads that didn't press A
/// follow the ones that did, keeping their relative order.
fn order(s: &State) -> Vec<usize> {
    let mut pads: Vec<_> = (0..PLAYERS).filter(|&p| s.seats[p].is_some()).collect();
    pads.sort_by_key(|&p| s.seating.iter().position(|id| id == &s.seats[p].as_ref().unwrap().id).unwrap_or(PLAYERS));
    pads
}

pub fn input(s: &mut State, a: Action) -> bool {
    match a {
        Action::Accept => {
            players::claim(s);
        }
        Action::Menu if connected(s) > 0 => {
            if s.console && !s.seating.is_empty() {
                s.reseat = Some(order(s).iter().filter_map(|&p| s.seats[p].as_ref().map(|pad| pad.id.clone())).collect());
            }
            s.modal = None;
        }
        Action::X if s.modal == Some(Modal::Party(Party::Offline)) => s.modal = Some(Modal::Party(Party::Searching)),
        Action::X => s.seating.clear(),
        Action::Back | Action::Guide => s.modal = None,
        Action::GuideHold => super::sleep_now(s),
        _ => {}
    }
    true
}

pub fn build(t: &mut Tree, s: &State, status: Party) {
    let pads = order(s);
    let frame = css().abs().left_pct(0.5).top_pct(0.5).translate_own(-0.5, -0.5).w(1160.0).grid();
    t.el("modal party", frame.pad(S7, S8).r(R_PANEL).bg(SURFACE), |t| {
        t.el("", css().flex().center().gap(S5), |t| {
            ic(t, "pad", Tone::None, false, css());
            t.text("h-m", h_m().grow(1.0), tr("Tryb imprezy"));
            t.text("", css().fs(T_M).fw(700.0).color(ACCENT), &format!("{} / {PLAYERS}", pads.len()));
        });
        let help = match status {
            _ if pads.len() == PLAYERS => tr("Wszystkie pady połączone. Możecie grać!"),
            Party::Searching => tr("Włącz znany pad lub przytrzymaj przycisk parowania na Xbox."),
            Party::Connecting => tr("Paruję pad…"),
            Party::Waiting(_) => tr("Pad sparowany. Czekam na połączenie…"),
            Party::Retry => tr("Spróbuj ponownie. Przytrzymaj przycisk parowania."),
            Party::Offline => tr("Nie można włączyć wyszukiwania Bluetooth."),
        };
        t.text("", css().mt(S4).fs(T_S).color(TEXT_2), help);
        t.el("", css().grid().mt(S6).gap(S2), |t| {
            for i in 0..PLAYERS {
                let claimed = i < s.seating.len();
                let color = if claimed {
                    ACCENT
                } else if i < pads.len() {
                    TEXT
                } else {
                    TEXT_3
                };
                t.el("", css().flex().center().h(H_2XL).gap(S5).pad(0.0, S5).r(R_CONTROL).bg(BG).color(color), |t| {
                    ic(t, if claimed { "check" } else { "pad" }, Tone::None, false, css());
                    t.text("", css().fs(T_S).fw(700.0), &trf("Gracz {0}", &[&(i + 1).to_string()]));
                    let label = pads.get(i).map_or_else(|| tr("Wolne miejsce").into(), |&p| players::row(s, p));
                    t.text("", css().grow(1.0).shrinks().ellipsis().fs(T_S), &label);
                    if let Some(seat) = pads.get(i).and_then(|&p| s.seats[p].as_ref()) {
                        let picture = match players::layout(&seat.label) {
                            Some(players::Layout::Ps4) => "ps4-pad",
                            Some(players::Layout::Ps5) => "ps5-pad",
                            None if seat.label.to_lowercase().contains("xbox") => "pair-pad",
                            None => return,
                        };
                        illo(t, "", css().rigid().w(120.0), picture);
                    }
                });
            }
        });
        if pads.len() < PLAYERS {
            t.el("pair-sony", css().flex().center().gap(S5).mt(S4), |t| {
                for (image, keys) in [("ps4-pair", "SHARE + PS"), ("ps5-pair", "Create + PS")] {
                    illo(t, "", css().rigid().w(156.0), image);
                    t.text("", css().fs(T_XS).fw(700.0).nowrap(), keys);
                }
                t.text("", css().fs(T_XS).color(TEXT_2).shrinks(), tr("Przytrzymaj, aż pasek zamiga."));
            });
        }
        t.text("", css().mt(S5).fs(T_S), tr("A lub krzyżyk ustala kolejność. Wciskajcie po kolei."));
        t.el("hints modal-hints", css().flex().center().gap(S7).h(H_L).mt(S4).fs(T_XS).color(TEXT_2), |t| {
            if !pads.is_empty() {
                let label = if t.playstation { tr("Options · Gotowe") } else { tr("Gotowe") };
                hint(t, &[Btn::Menu], label);
            }
            if status == Party::Offline {
                hint(t, &[Btn::X], "Spróbuj ponownie");
            } else if !s.seating.is_empty() {
                hint(t, &[Btn::X], "Od początku");
            }
            hint(t, &[Btn::B], "Wróć");
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Seat;

    fn pads(s: &mut State, ids: &[&str]) {
        let seats = std::array::from_fn(|p| ids.get(p).map(|id| Seat { id, label: "Xbox" }));
        players::seats_now(s, seats, true);
        s.pads = ids.len();
    }

    #[test]
    fn one_bond_at_a_time_until_the_fourth_pad() {
        let mut s = State::daily();
        s.console = true;
        pads(&mut s, &["aa"]);
        open(&mut s);
        assert!(poll(&s));
        let status = next(&mut s, Party::Searching, vec![Heard::Found("Xbox".into())]);
        assert_eq!(status, Party::Connecting);
        let waiting = next(&mut s, status, vec![Heard::Paired("BB".into()), Heard::Ended]);
        assert!(matches!(waiting, Party::Waiting(_)));
        s.modal = Some(Modal::Party(waiting));
        let sold = Path::new("unused");
        assert!(!discovery(&mut s, waiting, &mut None, sold, 0.1));
        pads(&mut s, &["aa", "bb"]);
        assert!(discovery(&mut s, waiting, &mut None, sold, 0.1));
        assert_eq!(s.modal, Some(Modal::Party(Party::Searching)));
        assert!(poll(&s));
        pads(&mut s, &["aa", "bb", "cc", "dd"]);
        assert!(!poll(&s));
        pads(&mut s, &[]);
        super::super::event(&mut s, "pad-off");
        assert!(poll(&s));
        input(&mut s, Action::Back);
        assert!(!poll(&s));
    }

    #[test]
    fn order_is_optional_and_stays_open_across_hotplug() {
        let mut s = State::daily();
        s.console = true;
        pads(&mut s, &["aa", "bb", "cc"]);
        open(&mut s);
        for id in ["cc", "cc", "bb", "missing"] {
            s.pressed_by = Some(id.into());
            input(&mut s, Action::Accept);
        }
        assert_eq!(s.buzz, ["cc", "bb"]);
        assert_eq!(order(&s), [2, 1, 0]);
        pads(&mut s, &["aa", "cc", "dd"]);
        assert_eq!(order(&s), [1, 0, 2]);
        input(&mut s, Action::X);
        assert_eq!(order(&s), [0, 1, 2]);
        for id in ["dd", "aa", "cc"] {
            s.pressed_by = Some(id.into());
            input(&mut s, Action::Accept);
        }
        assert!(poll(&s));
        input(&mut s, Action::Menu);
        assert_eq!(s.reseat.take().unwrap(), ["dd", "aa", "cc"]);
        assert_eq!(s.modal, None);
        open(&mut s);
        input(&mut s, Action::Accept);
        input(&mut s, Action::Back);
        assert!(s.reseat.is_none());
    }

    #[test]
    fn discovery_failure_and_delayed_connections_can_retry() {
        let mut s = State::daily();
        let retry = next(&mut s, Party::Connecting, vec![Heard::Failed("error".into()), Heard::Searching]);
        assert_eq!(retry, Party::Retry);
        let offline = next(&mut s, retry, vec![Heard::Ended]);
        s.modal = Some(Modal::Party(offline));
        assert!(!poll(&s));
        input(&mut s, Action::X);
        assert!(poll(&s));
        assert!(discovery(&mut s, Party::Waiting(0.1), &mut None, Path::new("unused"), 0.2));
        assert_eq!(s.modal, Some(Modal::Party(Party::Retry)));
    }
}
