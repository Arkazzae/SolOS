//! Settings › Podkręcanie (model::Oc; the console's side in overclock.rs, App::overclock): A on
//! its Procesor row, and the modals of an overclock. Turning it on starts the console once at the
//! new clock; that start's stability test; keeping what passed it; a trial that failed; turning it
//! off. Each says what the overclock asks of the board: cooling and a supply that keeps up.

use crate::input::Action;
use crate::model::{Modal, OC_TEST, OC_WARM, OWN_MHZ, OcCmd, OcFail, State, ghz, tr, trf};
use crate::screens::common::*;
use crate::ui::*;

/// A on the Procesor row: the question the clock's state asks; the safe answer in focus, but for
/// keeping a clock that passed its test.
pub fn open(s: &mut State) {
    let modal = match () {
        _ if s.oc.trial() => Modal::OcKeep,
        _ if s.oc.on() || s.oc.not_taken() => Modal::OcOff,
        _ => Modal::OcOn,
    };
    (s.modal, s.focus) = (Some(modal), usize::from(modal != Modal::OcKeep));
}

/// The trial's failure that leaves only a restart: a wrong result, a supply or heat the board could
/// not hold, with which the console must not go on at that clock (a wrong sum could reach the saves).
fn must_restart(s: &State) -> bool {
    matches!(s.oc.fail, Some(OcFail::Wrong | OcFail::Power | OcFail::Heat))
}

pub fn modal(t: &mut Tree, s: &State, modal: Modal) {
    let oc = &s.oc;
    let (clock, own) = (ghz(oc.offer.max(OWN_MHZ)), ghz(OWN_MHZ));
    let gain = format!("{} %", oc.offer.saturating_sub(OWN_MHZ) * 100 / OWN_MHZ);
    let degrees = |t: f32| format!("{}", t.round());
    let (icon, tone, title, why): (_, _, String, String) = match modal {
        Modal::OcOn => (
            "bolt",
            Tone::Accent,
            trf("Podkręcić procesor do {0}?", &[&clock]),
            trf(
                "Gry, którym brakuje mocy, przyspieszą nawet o {0}. Procesor dostanie wyższe napięcie i będzie się mocniej \
                 grzał: potrzebuje radiatora, najlepiej z wentylatorem, i zasilacza co najmniej 2,5 A. Konsola uruchomi się \
                 ponownie i przez minutę sprawdzi, czy liczy bez błędów. Jeśli się zawiesi, sama wróci do {1}.",
                &[&gain, &own],
            ),
        ),
        Modal::OcTest => {
            let left = oc.test_left.unwrap_or(OC_TEST).ceil().max(0.0).to_string();
            let now = oc.temp.map_or_else(String::new, |t| trf(", teraz {0} °C", &[&degrees(t)]));
            (
                "bolt",
                Tone::Accent,
                tr("Sprawdzam stabilność").into(),
                trf(
                    "Procesor pracuje na {0} pełną mocą: jeszcze {1} s{2}. Jeśli konsola się zawiesi, uruchomi się ponownie \
                     na {3}.",
                    &[&clock, &left, &now, &own],
                ),
            )
        }
        Modal::OcKeep => {
            let mut why = trf(
                "Minuta pełnej mocy bez błędu, najwyżej {0} °C. Jeśli w grze konsola się zawiesi albo obraz zacznie się \
                 psuć, wyłącz podkręcanie tutaj. Bez wyboru następne uruchomienie wróci do {1}.",
                &[&degrees(oc.peak), &own],
            );
            if oc.peak >= OC_WARM {
                why = format!("{why} {}", tr("Było gorąco: bez wentylatora procesor może zwalniać."));
            }
            ("bolt", Tone::Accent, trf("Zostawić {0}?", &[&clock]), why)
        }
        Modal::OcFailed => {
            let why = match oc.fail {
                Some(OcFail::Wrong) => trf(
                    "Na {0} procesor policzył coś źle, więc nie jest stabilny. Konsola uruchomi się ponownie na {1}, zanim \
                     taki błąd trafi do zapisów.",
                    &[&clock, &own],
                ),
                Some(OcFail::Power) => trf(
                    "Zasilacz nie nadążał i napięcie spadło. Podkręcony procesor potrzebuje zasilacza co najmniej 2,5 A i \
                     krótkiego kabla. Konsola uruchomi się ponownie na {0}.",
                    &[&own],
                ),
                Some(OcFail::Heat) => trf(
                    "Procesor doszedł do 85 °C i sam zwolnił. Bez radiatora z wentylatorem podkręcenie nic nie da. Konsola \
                     uruchomi się ponownie na {0}.",
                    &[&own],
                ),
                Some(OcFail::Start) | None => trf(
                    "Na {0} konsola się zawiesiła i uruchomiła ponownie na {1}. Nie każdy procesor to wytrzymuje; czasem \
                     pomaga lepsze chłodzenie albo zasilacz.",
                    &[&clock, &own],
                ),
            };
            ("warn", Tone::Danger, tr("Podkręcanie nie przeszło próby").into(), why)
        }
        _ => (
            "bolt",
            Tone::None,
            trf("Wrócić do {0}?", &[&own]),
            tr("Konsola uruchomi się ponownie z fabrycznym taktowaniem procesora. Gry, zapisy i ustawienia zostają.").into(),
        ),
    };
    let frame = css().abs().left_pct(0.5).top_pct(0.5).translate_own(-0.5, -0.5).w(1040.0).grid();
    let cols = vec![taffy::prelude::length(128.0), taffy::prelude::fr(1.0)];
    t.el("modal", frame.cols(cols).gap(S7).items(AlignItems::START).pad(S8, S8).r(R_PANEL).bg(SURFACE), |t| {
        ic(t, icon, tone, true, css());
        t.el("", css(), |t| {
            t.text("h-m", h_m(), &title);
            t.text("lead", lead().mt(S3), &why);
            let hints = css().rigid().flex().center().gap(S7).h(H_L).mt(S5).fs(T_XS).color(TEXT_2);
            match modal {
                Modal::OcTest => {
                    loadbar(t, css().mt(S6), 1.0 - oc.test_left.unwrap_or(OC_TEST) / OC_TEST);
                    t.el("hints modal-hints", hints, |t| hint(t, &[Btn::B], "Przerwij"));
                }
                Modal::OcFailed => {
                    let label = if must_restart(s) { trf("Uruchom ponownie na {0}", &[&own]) } else { tr("Rozumiem").into() };
                    opts_on(t, css().mt(S6), &[(&label, "", None)], 0, BG);
                    t.el("hints modal-hints", hints, |t| hint(t, &[Btn::A], "Wybierz"));
                }
                _ => {
                    let (yes, no): (String, String) = match modal {
                        Modal::OcOn => (tr("Uruchom na próbę").into(), tr("Zostaw").into()),
                        Modal::OcKeep => (trf("Zostaw {0}", &[&clock]), trf("Wróć do {0}", &[&own])),
                        _ => (tr("Uruchom ponownie").into(), tr("Zostaw").into()),
                    };
                    opts_on(t, css().mt(S6), &[(&yes, "", None), (&no, "", None)], s.focus, BG);
                    t.el("hints modal-hints", hints, |t| {
                        hint(t, &[Btn::A], "Wybierz");
                        hint(t, &[Btn::B], if modal == Modal::OcKeep { "Później" } else { "Zostaw" });
                    });
                }
            }
        });
    });
}

/// Their buttons. The test only stops, at the board's own clock; a failure that leaves only a restart
/// takes no B.
pub fn input(s: &mut State, a: Action) -> bool {
    let Some(modal) = s.modal else { return false };
    let two = matches!(modal, Modal::OcOn | Modal::OcKeep | Modal::OcOff);
    match (modal, a) {
        (Modal::OcTest, Action::Back) => s.oc.cmd = Some(OcCmd::Stop),
        (Modal::OcFailed, Action::Accept) if must_restart(s) => s.oc.cmd = Some(OcCmd::Restart),
        (Modal::OcFailed, Action::Accept | Action::Back) if !must_restart(s) => (s.modal, s.oc.fail) = (None, None),
        (_, Action::Up | Action::Down) if two => s.focus = usize::from(a == Action::Down),
        (_, Action::Back) if two => s.modal = None,
        (_, Action::Accept) if two => {
            s.modal = None;
            s.oc.cmd = match (modal, s.focus) {
                (Modal::OcOn, 0) => Some(OcCmd::Try),
                (Modal::OcOff, 0) => Some(OcCmd::Off),
                (Modal::OcKeep, 0) => Some(OcCmd::Keep),
                (Modal::OcKeep, _) => Some(OcCmd::Restart),
                _ => None,
            };
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board() -> State {
        let mut s = State::daily();
        (s.oc.offer, s.oc.mhz, s.oc.kept) = (1300, 1000, Some(0));
        s
    }

    #[test]
    fn the_row_asks_what_its_clock_needs() {
        let mut s = board();
        open(&mut s);
        assert_eq!((s.modal, s.focus), (Some(Modal::OcOn), 1), "on, asked, Zostaw in focus");
        assert!(input(&mut s, Action::Accept));
        assert_eq!((s.modal, s.oc.cmd), (None, None), "Zostaw does nothing");
        open(&mut s);
        input(&mut s, Action::Up);
        input(&mut s, Action::Accept);
        assert_eq!(s.oc.cmd, Some(OcCmd::Try));

        // On trial: keep it, or go back; B leaves it for this start.
        let mut s = board();
        s.oc.mhz = 1300;
        open(&mut s);
        assert_eq!((s.modal, s.focus), (Some(Modal::OcKeep), 0));
        input(&mut s, Action::Back);
        assert_eq!((s.modal, s.oc.cmd), (None, None));
        open(&mut s);
        input(&mut s, Action::Down);
        input(&mut s, Action::Accept);
        assert_eq!(s.oc.cmd, Some(OcCmd::Restart));

        // Kept: off. Kept, but not running: off too.
        for mhz in [1300, 1000] {
            let mut s = board();
            (s.oc.mhz, s.oc.kept) = (mhz, Some(1300));
            open(&mut s);
            assert_eq!(s.modal, Some(Modal::OcOff));
            input(&mut s, Action::Up);
            input(&mut s, Action::Accept);
            assert_eq!(s.oc.cmd, Some(OcCmd::Off));
        }
    }

    #[test]
    fn a_failed_test_leaves_only_a_restart() {
        let mut s = board();
        (s.modal, s.oc.fail) = (Some(Modal::OcFailed), Some(OcFail::Wrong));
        assert!(!input(&mut s, Action::Back), "no way round it");
        assert_eq!(s.modal, Some(Modal::OcFailed));
        input(&mut s, Action::Accept);
        assert_eq!(s.oc.cmd, Some(OcCmd::Restart));
        // A trial start that did not come back: only said.
        let mut s = board();
        (s.modal, s.oc.fail) = (Some(Modal::OcFailed), Some(OcFail::Start));
        input(&mut s, Action::Back);
        assert_eq!((s.modal, s.oc.cmd), (None, None));
        // The test: B stops it.
        let mut s = board();
        s.modal = Some(Modal::OcTest);
        assert!(!input(&mut s, Action::Accept));
        input(&mut s, Action::Back);
        assert_eq!(s.oc.cmd, Some(OcCmd::Stop));
    }
}
