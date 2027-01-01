//! The first run (SCREENS from boot to games-done in makieta.js): the boot
//! screen, pairing the first pad, which is all a console without one can
//! show, and the four steps of the setup: language, the TV's edges, sleep
//! instead of power off, and games. Every step sits in the same frame
//! (setup()), inside the 5% title-safe area, flat black.

use crate::batch::Rgba;
use crate::input::Action;
use super::players::{self, Layout};
use crate::model::{self, Art, DONE, PAIR, Screen, State, fmt, gier, progress, tr, trf};
use crate::screens::common::*;
use crate::screens::{Then, go};
use crate::ui::*;

const BLACK_BG: Rgba = Rgba::hex(0x000000);

pub fn build(t: &mut Tree, s: &State) {
    match s.screen {
        Screen::Boot => boot(t, s),
        Screen::Pair | Screen::PairLost => pair(t, s),
        Screen::PairConnecting => connecting(t, s),
        Screen::PairDone => pair_done(t, s),
        Screen::Lang => lang(t, s),
        Screen::Edges => edges(t, s),
        Screen::EdgesFit => edges_fit(t, s),
        Screen::Sleep => sleep(t, s),
        Screen::Games => games(t, s),
        Screen::GamesUsbWait => usb_wait(t, s),
        Screen::GamesUsb => usb(t, s),
        Screen::GamesSd => sd(t, s),
        Screen::GamesSdOff => sd_off(t, s, if s.handheld { tr("Gdy konsola się wyłączy, wyjmij kartę.") }
            else { tr("Gdy ekran zgaśnie, odłącz zasilanie i wyjmij kartę.") }),
        Screen::PowerOff if s.cell.is_some_and(crate::handheld::Battery::empty) => empty(t, s),
        Screen::PowerOff => sd_off(t, s, if s.handheld { tr("Konsola za chwilę się wyłączy.") }
            else { tr("Gdy ekran zgaśnie, możesz odłączyć zasilanie.") }),
        Screen::Off | Screen::Asleep => t.leaf("off", css().fill().bg(BLACK_BG)),
        Screen::GamesScan => games_scan(t, s),
        Screen::GamesDone => games_done(t, s),
        _ => {}
    }
}

/// The frame of every setup screen: the brand, the step's progress and the
/// pad's status on top, the body in the middle, the hints below.
pub fn setup(t: &mut Tree, s: &State, step: Option<usize>, body: impl FnOnce(&mut Tree), hints: impl FnOnce(&mut Tree))
{
    t.el("safe", css().abs().left(SAFE_X).right(SAFE_X).top(SAFE_Y).bottom(SAFE_Y).col(), |t| {
        t.el("setup-top", css().rigid().flex().center().gap(S7).h(H_L), |t| {
            brand(t);
            if let Some(n) = step.filter(|_| !s.setup_done) {
                t.el("progress", css().flex().center().gap(S5).fs(T_XS).color(TEXT_2), |t| {
                    let steps = progress(s);
                    let (n_, all) = (n.to_string(), steps.len().to_string());
                    t.text("", css(), &trf("Krok {0} z {1} · {2}", &[&n_, &all, tr(steps[n - 1])]));
                    dots(t, "dots", steps.len(), n - 1, n - 1, css());
                });
            }
            status(t, s, css().ml_auto());
        });
        t.el("setup-body", css().grow(1.0).min_h(0.0).col().justify(JustifyContent::CENTER), body);
        t.el("hints", css().rigid().flex().center().gap(S7).h(H_L).fs(T_XS).color(TEXT_2), hints);
    });
}

/// The step of the games: the last during the setup, none after it.
/// Krawędzie ekranu's row in Settings › Obraz, where its calibration comes back to.
fn edges_row() -> usize {
    model::SETTINGS[0].opts.iter().position(|o| o.id == "video.edges").unwrap_or(0)
}

fn games_step(s: &State) -> Option<usize> {
    (!s.setup_done).then_some(progress(s).len())
}

/// .split: text on the left, the 720 illustration (or another panel) on the right.
fn split(t: &mut Tree, left: impl FnOnce(&mut Tree), right: impl FnOnce(&mut Tree)) {
    split_as(t, "split", left, right);
}

/// A split of more classes (split-panel, whose loading bar is wider).
pub fn split_as(t: &mut Tree, class: &str, left: impl FnOnce(&mut Tree), right: impl FnOnce(&mut Tree)) {
    let width = if t.handheld { 560.0 } else { 720.0 };
    let cols = vec![taffy::prelude::minmax(taffy::prelude::length(0.0), taffy::prelude::fr(1.0)), taffy::prelude::length(width)];
    t.el(class, css().grid().cols(cols).gap(S8).items(AlignItems::CENTER), |t| {
        left(t);
        right(t);
    });
}

/// .center: a column of things centred, text too.
pub fn center(t: &mut Tree, body: impl FnOnce(&mut Tree)) {
    t.el("center", css().col().center().text_center(), body);
}

/// The lead in a centred column, as wide as it needs.
pub fn center_lead(t: &mut Tree, text: &str) {
    t.text("lead", lead().ml_auto().mr_auto().max_w_none(), text);
}

/// The "searching" status: three dots stepping, and what is awaited.
pub fn seeking(t: &mut Tree, s: &State, text: &str) {
    t.el("pair-status", css().flex().center().gap(S5).mt(S7).fs(T_S), |t| {
        dots(t, "seek dots", 3, s.seek_step % 3, 0, css());
        t.text("", css(), text);
    });
}

fn boot(t: &mut Tree, s: &State) {
    let boot = css().fill().grid().place_center().align_content(AlignContent::CENTER).gap(S7).bg(BLACK_BG);
    t.el("boot", boot, |t| {
        brand_lg(t);
        loadbar(t, css().mt(-S2), s.timer_share());
    });
}

fn pair(t: &mut Tree, s: &State) {
    let copy = &PAIR[usize::from(s.en())];
    if s.pair_dim {
        return dim(t, s, copy.dim[0], copy.dim[1]);
    }
    let (title, lead_text) = if s.lost {
        (tr("Nie widzę pada"), tr("Włącz znany pad przyciskiem Xbox lub PS. Nowy sparuj według instrukcji."))
    } else if s.handheld {
        (tr("Pad dla kolejnego gracza"), tr("Wbudowane przyciski zostają Graczem 1, a pad Bluetooth dołączy jako następny gracz."))
    } else {
        (copy.title, copy.lead)
    };
    let body = |t: &mut Tree| {
        let status = |t: &mut Tree| {
            if s.pair_error {
                let error = css().flex().center().gap(S5).mt(S7).fs(T_S).color(DANGER);
                t.el("pair-status is-error", error, |t| {
                    t.icon("", css(), "warn", I_L);
                    t.text("", css(), copy.err);
                });
            } else {
                seeking(t, s, copy.seeking);
            }
        };
        if s.handheld {
            split(
                t,
                |t| {
                    t.el("", css(), |t| {
                        t.text("h-l", h_l(), title);
                        t.text("lead", lead(), lead_text);
                        steps(t, &copy.steps);
                        status(t);
                    });
                },
                |t| illo(t, "", css().w(720.0), "tsp-pad"),
            );
        } else {
            // With no pad yet, every model's instructions must be visible without input.
            t.text("h-l", h_l(), title);
            t.text("lead", lead().max_w_none().mt(S3), lead_text);
            let cards = css().grid().cols(vec![taffy::prelude::fr(1.0); 3]).gap(S5).mt(S6);
            t.el("pair-models", cards, |t| {
                let models = [("Xbox Series", "pair-pad"), ("DualShock 4", "ps4-pair"), ("DualSense", "ps5-pair")];
                for ((name, image), instruction) in models.into_iter().zip(copy.steps) {
                    let card = css().col().center().pad(S5, S6).r(R_PANEL).bg(SURFACE);
                    t.el("pair-model", card, |t| {
                        t.text("", css().fs(T_M).fw(700.0), name);
                        let width = if s.pair_hints { 240.0 } else { 360.0 };
                        illo(t, "", css().w(width).mt(S3).mb(S4), image);
                        let text = instruction.split_once(" · ").map_or(instruction, |(_, text)| text);
                        t.text("", css().fs(T_S).w_full().text_center(), text);
                    });
                }
            });
            status(t);
        }
        if s.pair_hints && !s.handheld {
            let bx = css().mt(S6).max_w(MEASURE_L).pad(S5, S6).r(R_PANEL).bg(SURFACE).fs(T_XS).color(TEXT_2);
            t.el("hints-box", bx, |t| {
                t.text("", css().mb(S2).fs(T_S).color(TEXT), copy.more_title);
                t.el("", css(), |t| {
                    for (i, more) in copy.more.iter().enumerate() {
                        let li = if i > 0 { css().mt(S2) } else { css() };
                        let dash = FontPatch { color: Some(TEXT_3), ..FontPatch::default() };
                        t.rich("", li, &[("– ", Some(dash)), (more, None)]);
                    }
                });
            });
        } else if s.lost && s.console && s.cec {
            // The TV answers over HDMI-CEC: its remote can go on without a pad.
            foot(t, tr("Pilot telewizora też działa: OK przejdzie dalej bez pada."));
        } else {
            foot(t, copy.foot);
        }
    };
    setup(t, s, None, body, |_| {});
}

/// A screen dimmed to protect the TV (OLED): black, the message small and
/// somewhere else every minute. The pairing screen's after ten minutes, the
/// menus' after five idle ones (screens::DIM_AFTER).
pub fn dim(t: &mut Tree, s: &State, line: &str, under: &str) {
    let (x, y) = [(160.0, 140.0), (1000.0, 760.0), (240.0, 780.0), (1060.0, 180.0)][s.dim_pos % 4];
    t.el("dim", css().fill().bg(BLACK_BG), |t| {
        t.el("dim-msg", css().abs().left(x).top(y).w(760.0).fs(T_S).color(TEXT_3), |t| {
            t.anon(line);
            t.text("", css().mt(S2).fs(T_XS).color(Rgba::hex(0x6e6e74)), under);
        });
    });
}

fn connecting(t: &mut Tree, s: &State) {
    let copy = &PAIR[usize::from(s.en())];
    let body = |t: &mut Tree| {
        center(t, |t| {
            ic(t, "pad", Tone::None, true, css().mb(S6));
            t.text("h-l", h_l(), copy.connecting);
            loadbar(t, css().mt(S7), s.timer_share());
        });
    };
    setup(t, s, None, body, |_| {});
}

fn pair_done(t: &mut Tree, s: &State) {
    let copy = &DONE[usize::from(s.en())];
    let body = |t: &mut Tree| {
        center(t, |t| {
            let picture = match players::current(s) {
                Some(Layout::Ps4) => "ps4-accept",
                Some(Layout::Ps5) => "ps5-accept",
                None => "pad-a",
            };
            illo(t, "illo-md", css().w(600.0).mb(S7), picture);
            t.text("h-l", h_l(), copy.title);
            // A second pad paired from Settings is not Player 1.
            match crate::screens::players::paired_player(s) {
                1 => center_lead(t, copy.lead),
                n => center_lead(t, &trf("Krótka wibracja to potwierdzenie. Ten pad to Gracz {0}.", &[&n.to_string()])),
            }
            let press = css().flex().center().gap(S5).mt(S7).h(H_2XL).pad4(0.0, S7, 0.0, S2).r(R_PILL).bg(SURFACE_2);
            t.el("press-a", press.fs(T_M).fw(700.0), |t| {
                if t.playstation {
                    btn(t, Btn::A);
                    t.text("", css(), tr("Naciśnij krzyżyk, aby przejść dalej"));
                    return;
                }
                // The one place colour teaches the hardware: the pad's green A, in a ring.
                let a = g_xl(Btn::A).bg(BG).color(PAD_A).ring(3.0, SURFACE_3);
                t.text("g g-a g-xl g-tint", a, "A");
                t.text("", css(), copy.press);
            });
            let wrong = s.wrong_btn.as_ref().filter(|_| !t.playstation).map(|b| format!("{}{b}{}", copy.wrong.0, copy.wrong.1));
            t.text("wrong", css().min_h(H_XS).mt(S5).fs(T_S).color(ACCENT), wrong.as_deref().unwrap_or(""));
        });
    };
    setup(t, s, None, body, |_| {});
}

/// .g-xl: a glyph as large as a "press A" button holds.
fn g_xl(b: Btn) -> Css {
    g_css(b).min_w(H_2XL - S4).h(H_2XL - S4).fs(T_L)
}

/// The Xbox button drawn: the Xbox sphere (.g-guide).
fn guide_xl(t: &mut Tree) {
    if t.playstation {
        t.text("g g-guide g-xl", g_xl(Btn::A), "PS");
    } else {
        t.el("g g-guide g-xl", g_xl(Btn::A), |t| t.icon("", css(), "xbox", 52));
    }
}

fn lang(t: &mut Tree, s: &State) {
    if s.handheld {
        return handheld_lang(t, s);
    }
    let ask = !s.cec_lang;
    let body = |t: &mut Tree| {
        split(
            t,
            |t| {
                t.el("", css(), |t| {
                    t.text("h-l", h_l(), if ask { "Language · Język" } else { "Język" });
                    if ask {
                        let both = "The TV didn’t report its language. Pick one.\nTelewizor nie podał języka. Wybierz.";
                        t.rich("lead", lead(), &[(both, None)]);
                    } else {
                        t.text("lead", lead(), tr("Ustawiony według telewizora. Wystarczy potwierdzić."));
                    }
                });
            },
            |t| opts(t, css(), &[("Polski", if ask { "" } else { tr("z ustawień telewizora") }, None), ("English", "", None)], s.focus),
        );
    };
    setup(t, s, Some(1), body, |t| hint(t, &[Btn::A], if ask { "Select · Wybierz" } else { "Wybierz" }));
}

/// The overscan check: an orange frame and corners exactly on the signal's edge.
fn edge(t: &mut Tree) {
    t.el("edge", css().fill().z(1), |t| {
        t.leaf("edge-line", css().fill().border(4.0, ACCENT));
        for (class, sides) in [
            ("corner tl", [28.0, 0.0, 0.0, 28.0]),
            ("corner tr", [28.0, 28.0, 0.0, 0.0]),
            ("corner bl", [0.0, 0.0, 28.0, 28.0]),
            ("corner br", [0.0, 28.0, 28.0, 0.0]),
        ] {
            let mut corner = css().abs().size(160.0, 160.0).border_sides(sides, ACCENT);
            corner = if sides[3] > 0.0 { corner.left(0.0) } else { corner.right(0.0) };
            corner = if sides[0] > 0.0 { corner.top(0.0) } else { corner.bottom(0.0) };
            t.leaf(class, corner);
        }
    });
}

fn edges(t: &mut Tree, s: &State) {
    edge(t);
    let body = |t: &mut Tree| {
        split(
            t,
            |t| {
                t.el("", css(), |t| {
                    t.text("h-l", h_l(), tr("Czy widzisz wszystkie cztery narożniki?"));
                    let why = tr("Narożniki ramki leżą na samej krawędzi obrazu. Jeśli któregoś nie widać, telewizor ucina brzegi.");
                    t.text("lead", lead(), why);
                });
            },
            |t| opts(t, css(), &[(tr("Tak, widzę wszystkie"), "", None), (tr("Nie, któregoś brakuje"), tr("Dopasujemy obraz"), None)], s.focus),
        );
    };
    setup(t, s, Some(2), body, |t| {
        hint(t, &[Btn::A], "Wybierz");
        hint(t, &[Btn::B], "Wstecz");
    });
}

fn edges_fit(t: &mut Tree, s: &State) {
    edge(t);
    let body = |t: &mut Tree| {
        split(
            t,
            |t| {
                t.el("", css(), |t| {
                    t.text("h-l", h_l(), tr("Dopasuj obraz"));
                    t.text("lead", lead(), tr("Zmniejszaj obraz, aż zobaczysz wszystkie cztery narożniki."));
                    let better = tr(" w menu telewizora włącz tryb „Dopasuj do ekranu”, „Just Scan” albo „1:1”. Wtedy telewizor nic nie ucina i nie rozmywa pikseli, a tutaj zostaje 100 %.");
                    tip(t, "tip", "info", Tone::None, &[(tr("Lepszy sposób:"), bold()), (better, None)], css());
                });
            },
            |t| {
                t.el("cal", css().grid().gap(S5), |t| {
                    t.text("cal-val", css().fs(T_XL).fw(700.0).tnum(), &format!("{} %", fmt(s.cal_draft)));
                    t.el("cal-bar", css().h(16.0).r(R_PILL).bg(SURFACE_2).clip(), |t| {
                        t.leaf("", css().w_pct((s.cal_draft - 84.0) / 16.0).h_full().r(R_PILL).bg(TEXT));
                    });
                    let legend = css().flex().justify(JustifyContent::SPACE_BETWEEN).fs(T_XS).color(TEXT_2);
                    t.el("cal-legend", legend, |t| {
                        triangle_text(t, "triLeft", tr("mniejszy"), true);
                        triangle_text(t, "triRight", tr("większy"), false);
                    });
                });
            },
        );
    };
    setup(t, s, Some(2), body, |t| {
        hint(t, &[Btn::Dpad], tr("Zmień"));
        hint(t, &[Btn::A], "Zapisz");
        hint(t, &[Btn::B], "Anuluj");
    });
}

/// "◂ mniejszy", "większy ▸" at 24 px: the triangles from the icon atlas, as
/// wide as DejaVu Sans' glyphs (Figtree has none), a space from the word.
fn triangle_text(t: &mut Tree, icon: &str, word: &str, before: bool) {
    let font = Font { size: T_XS, ..Font::TV };
    let space = font.width(" ");
    let top = font.baseline() - 1042.0 / 2048.0 * T_XS;
    t.el("", css().flex(), |t| {
        let tri = |t: &mut Tree, side: Css| {
            t.el("", side.rel().rigid().size(1028.0 / 2048.0 * T_XS, font.line_px()), |t| {
                t.icon("", css().abs().left(0.0).top(top), icon, 12);
            });
        };
        if before {
            tri(t, css().mr(space));
            t.text("", css(), word);
        } else {
            t.text("", css(), word);
            tri(t, css().ml(space));
        }
    });
}

/// A handheld's language: no TV to ask, so both languages say it.
fn handheld_lang(t: &mut Tree, s: &State) {
    let body = |t: &mut Tree| {
        split(
            t,
            |t| {
                t.el("", css(), |t| {
                    t.text("h-l", h_l(), "Language · Język");
                    t.rich("lead", lead(), &[("Pick the console’s language.\nWybierz język konsoli.", None)]);
                    illo(t, "", css().w(420.0).mt(S6), "tsp-a");
                });
            },
            |t| opts(t, css(), &[("Polski", "", None), ("English", "", None)], s.focus),
        );
    };
    setup(t, s, Some(1), body, |t| hint(t, &[Btn::A], "Select · Wybierz"));
}

/// A handheld's buttons, where the TV's sleep step is: its power button sleeps and wakes it (held,
/// its menu), its Menu button opens the game's menu.
fn handheld_buttons(t: &mut Tree, s: &State) {
    let body = |t: &mut Tree| {
        split(
            t,
            |t| {
                t.el("", css(), |t| {
                    t.text("h-l", h_l(), tr("Dwa przyciski"));
                    t.el("rules", css().grid().gap(S6).mt(S7), |t| {
                        let rule = |t: &mut Tree, glyph: &dyn Fn(&mut Tree), title: &str, what: &str| {
                            let cols = vec![taffy::prelude::length(144.0), taffy::prelude::fr(1.0)];
                            t.el("rule", css().grid().cols(cols).gap(S6).items(AlignItems::CENTER), |t| {
                                let g = css().grid().place_center().align_content(AlignContent::CENTER).gap(S2).h(128.0);
                                t.el("rule-g", g.r(R_PANEL).bg(SURFACE).fs(T_XS).color(TEXT_2), |t| glyph(t));
                                t.el("", css(), |t| {
                                    t.text("rule-t", css().fs(T_M).fw(700.0).lh(1.15), tr(title));
                                    t.text("rule-d", css().mt(S2).fs(T_XS).color(TEXT_2), tr(what));
                                });
                            });
                        };
                        let power = |t: &mut Tree| t.icon("", css().color(TEXT), "power", I_XL);
                        rule(
                            t,
                            &power,
                            "Zasilanie usypia",
                            "Gra czeka, gdzie jest, a drugie naciśnięcie ją przywraca. Przytrzymany: menu z wyłączaniem.",
                        );
                        rule(
                            t,
                            &menu_glyph,
                            "Menu otwiera menu gry",
                            "Zapis stanu i wyjście. Z przyciskiem głośności zmienia jasność ekranu.",
                        );
                    });
                });
            },
            |t| illo(t, "", css().w(720.0), "tsp-power"),
        );
    };
    setup(t, s, Some(2), body, |t| {
        hint(t, &[Btn::A], "Dalej");
        hint(t, &[Btn::B], "Wstecz");
    });
}

/// The handheld's Menu button drawn: a ring with three dots in a triangle, its mark.
fn menu_glyph(t: &mut Tree) {
    let ring = g_xl(Btn::A).bg(SURFACE_2).border(5.0, TEXT).rel();
    t.el("g g-menu g-xl", ring, |t| {
        for (x, y) in [(0.5, 0.3), (0.32, 0.62), (0.68, 0.62)] {
            let dot = css().abs().left_pct(x).top_pct(y).translate_own(-0.5, -0.5).size(16.0, 16.0).r(R_PILL).bg(TEXT);
            t.leaf("", dot);
        }
    });
}

fn sleep(t: &mut Tree, s: &State) {
    if s.handheld {
        return handheld_buttons(t, s);
    }
    let cec = s.cec;
    let body = |t: &mut Tree| {
        split(
            t,
            |t| {
                t.el("", css(), |t| {
                    t.text("h-l", h_l(), tr("Usypiaj zamiast wyłączać"));
                    t.el("rules", css().grid().gap(S6).mt(S7), |t| {
                        let rule = |t: &mut Tree, glyph: &dyn Fn(&mut Tree), title: &str, what: &str| {
                            let cols = vec![taffy::prelude::length(144.0), taffy::prelude::fr(1.0)];
                            t.el("rule", css().grid().cols(cols).gap(S6).items(AlignItems::CENTER), |t| {
                                let g = css().grid().place_center().align_content(AlignContent::CENTER).gap(S2).h(128.0);
                                t.el("rule-g", g.r(R_PANEL).bg(SURFACE).fs(T_XS).color(TEXT_2), |t| glyph(t));
                                t.el("", css(), |t| {
                                    t.text("rule-t", css().fs(T_M).fw(700.0).lh(1.15), title);
                                    t.text("rule-d", css().mt(S2).fs(T_XS).color(TEXT_2), what);
                                });
                            });
                        };
                        let held = |t: &mut Tree| {
                            guide_xl(t);
                            t.text("", css(), "przytrzymaj");
                        };
                        let pressed = |t: &mut Tree| {
                            guide_xl(t);
                            t.text("", css(), tr("naciśnij"));
                        };
                        let plug = |t: &mut Tree| t.icon("", css().color(TEXT), "plug", I_XL);
                        let sleeps = if cec {
                            tr("Konsola i telewizor zasypiają. Gra czeka dokładnie w tym miejscu, w którym jest.")
                        } else {
                            tr("Konsola zasypia, a gra czeka. Telewizor wyłącz pilotem: nie odpowiada na sterowanie przez HDMI (CEC).")
                        };
                        let wakes = if cec {
                            tr("Telewizor sam się włączy i przełączy na konsolę, a gra wróci od razu.")
                        } else {
                            tr("Telewizor włącz pilotem. Gra wróci od razu.")
                        };
                        if t.playstation {
                            rule(t, &held, tr("Przytrzymaj PS, żeby uśpić konsolę"), sleeps);
                            rule(t, &pressed, tr("Naciśnij PS, żeby obudzić konsolę"), wakes);
                        } else {
                            rule(t, &held, tr("Uśpij: przytrzymaj przycisk Xbox"), sleeps);
                            rule(t, &pressed, tr("Obudź: naciśnij przycisk Xbox na padzie"), wakes);
                        }
                        let power = tr("Bez prądu pad nie obudzi konsoli. Zawieszone gry przetrwają, ale wrócą dopiero z ekranu startowego.");
                        rule(t, &plug, tr("Zostaw zasilanie podłączone"), power);
                    });
                    if !cec {
                        foot(t, tr("Sterowanie telewizorem możesz sprawdzić później w Ustawienia › Telewizor."));
                    }
                });
            },
            |t| {
                let picture = match players::current(s) {
                    Some(Layout::Ps4) => "ps4-power",
                    Some(Layout::Ps5) => "ps5-power",
                    None => "power-on",
                };
                illo(t, "", css().w(720.0), picture);
            },
        );
    };
    setup(t, s, Some(3), body, |t| {
        hint(t, &[Btn::A], "Dalej");
        hint(t, &[Btn::B], "Wstecz");
    });
}

/// The SOL drive's folders, as the computer shows them: on a console's
/// run as its card has them. No bios folder: Sol supports no BIOS, its
/// emulators having their own.
fn tree(t: &mut Tree) {
    let (dirs, _) = crate::games::card_folders();
    t.el("tree", css().pad(S6, S6).r(R_PANEL).bg(SURFACE).fs(T_XS), |t| {
        t.el("tree-root", css().flex().center().gap(S3).mb(S2).fs(T_S).fw(700.0), |t| {
            let tile = css().rigid().grid().place_center().size(H_S, H_S).r(R_CONTROL).bg(SURFACE_2).color(TEXT);
            t.el("ic", tile, |t| t.icon("", css(), "drive", I_S));
            t.anon("SOL");
        });
        t.el("", css(), |t| {
            let branch = |t: &mut Tree| {
                // The line from the drive's middle to the name's: left and bottom, rounded where they meet.
                t.el("", css().abs().left(24.0).top(-4.0).size(12.0, 24.0).clip(), |t| {
                    t.leaf("", css().abs().left(0.0).top(-24.0).size(24.0, 48.0).r(8.0).border(2.0, LINE));
                });
            };
            for dir in &dirs {
                t.el("", css().rel().pad4(S1, 0.0, S1, S7).color(TEXT_2), |t| {
                    branch(t);
                    t.text("", css(), dir);
                });
            }
            t.el("", css().rel().pad4(S1, 0.0, S1, S7).color(TEXT_2), |t| {
                branch(t);
                t.text("", css(), tr("Jak dodać gry.txt"));
            });
        });
    });
}

/// The ways step 4 offers: the USB drive where the console has it (the
/// mockup), else the WebUI; the card; later (or back, after the setup).
#[derive(Clone, Copy)]
enum Way {
    Usb,
    Sd,
    Web,
    Later,
}

fn ways(s: &State) -> Vec<Way> {
    if s.usb_disk { vec![Way::Usb, Way::Sd, Way::Later] } else { vec![Way::Sd, Way::Web, Way::Later] }
}

/// Back on the step of the games from the WebUI: its row in focus.
pub(crate) fn focus_webui(s: &mut State) {
    s.focus = ways(s).iter().position(|w| matches!(w, Way::Web)).unwrap_or(0);
}

fn games(t: &mut Tree, s: &State) {
    let done = s.setup_done;
    let body = |t: &mut Tree| {
        split(
            t,
            |t| {
                t.el("", css(), |t| {
                    t.text("h-l", h_l(), tr("Dodaj swoje gry"));
                    // Sol supports no BIOS, its emulators having their own: no asking for one.
                    let one = if s.usb_disk {
                        tr("Sol nie zawiera żadnych gier, a BIOS-ów nie potrzebuje. Oba sposoby prowadzą do tego samego dysku SOL z folderami systemów.")
                    } else {
                        tr("Sol nie zawiera żadnych gier, a BIOS-ów nie potrzebuje. Wgrasz gry na kartę z folderami systemów, w komputerze albo przez WebUI.")
                    };
                    t.text("lead", lead(), one);
                    let rows: Vec<_> = ways(s)
                        .into_iter()
                        .map(|way| match way {
                            Way::Usb => (
                                tr("Kablem USB z komputera"),
                                tr("Konsola pojawi się w komputerze jako dysk. Niczego nie wyłączasz."),
                                Some(("usb", Tone::None)),
                            ),
                            Way::Sd => (
                                tr("Przez kartę SD"),
                                tr("Konsola się wyłączy, a kartę wkładasz do czytnika w komputerze."),
                                Some(("sd", Tone::None)),
                            ),
                            Way::Web => (
                                tr("Przez WebUI"),
                                tr("Przeglądarka na komputerze albo telefonie, w sieci domowej. Konsola działa dalej."),
                                Some(("globe", Tone::None)),
                            ),
                            Way::Later => (
                                if done { tr("Wróć") } else { tr("Później") },
                                if done { "" } else { tr("Instrukcja zostanie na ekranie startowym.") },
                                Some(("later", Tone::None)),
                            ),
                        })
                        .collect();
                    opts(t, css().mt(S7), &rows, s.focus);
                });
            },
            tree,
        );
    };
    setup(t, s, games_step(s), body, |t| {
        hint(t, &[Btn::A], "Wybierz");
        hint(t, &[Btn::B], "Wstecz");
    });
}

fn usb_wait(t: &mut Tree, s: &State) {
    let body = |t: &mut Tree| {
        split(
            t,
            |t| {
                t.el("", css(), |t| {
                    t.text("h-l", h_l(), tr("Podłącz kabel USB"));
                    // The handheld's USB-C on its bottom edge, which charges it too; the Zero 2 W's
                    // middle micro-USB (PWR only powers it).
                    let plug = if s.handheld {
                        tr("Kabel USB-C do gniazda na dolnej krawędzi konsoli, tego do ładowania.")
                    } else {
                        tr("Wtyczka micro-USB do gniazda USB konsoli: środkowego, nie PWR.")
                    };
                    steps(t, &[plug, tr("Drugi koniec do komputera. Pojawi się dysk SOL.")]);
                    seeking(t, s, tr("Czekam na komputer"));
                    foot(t, tr("Nic się nie dzieje? Niektóre kable tylko ładują. Potrzebny jest kabel z przesyłem danych."));
                });
            },
            |t| illo(t, "", css().w(720.0), crate::screens::home::own_picture(s, "usb-cable")),
        );
    };
    setup(t, s, games_step(s), body, |t| hint(t, &[Btn::B], "Wstecz"));
}

fn usb(t: &mut Tree, s: &State) {
    let body = |t: &mut Tree| {
        split(
            t,
            |t| {
                t.el("", css(), |t| {
                    t.text("h-l", h_l(), tr("Dysk SOL jest w komputerze"));
                    t.text("lead", lead(), tr("Skopiuj gry do folderów systemów. Potem wysuń dysk w komputerze."));
                    tip(t, "tip", "info", Tone::None, &[(tr("Dopóki dysk jest w komputerze, konsola nie widzi gier."), None)], css());
                });
            },
            tree,
        );
    };
    setup(t, s, games_step(s), body, |_| {});
}

fn sd(t: &mut Tree, s: &State) {
    let last = if s.handheld && s.setup_done {
        tr("Wrzuć gry, włóż kartę z powrotem i włącz konsolę przyciskiem zasilania. Sama znajdzie nowe gry.")
    } else if s.handheld {
        tr("Wrzuć gry, włóż kartę z powrotem i włącz konsolę przyciskiem zasilania. Konfiguracja wróci do tego kroku.")
    } else if s.setup_done {
        tr("Wrzuć gry, włóż kartę z powrotem i podłącz zasilanie. Konsola sama znajdzie nowe gry.")
    } else {
        tr("Wrzuć gry, włóż kartę z powrotem i podłącz zasilanie. Konfiguracja wróci do tego kroku.")
    };
    let body = |t: &mut Tree| {
        split(
            t,
            |t| {
                t.el("", css(), |t| {
                    t.text("h-l", h_l(), tr("Gry przez kartę SD"));
                    steps(
                        t,
                        &[
                            tr("Naciśnij A. Konsola zapisze wszystko i bezpiecznie się wyłączy."),
                            if s.handheld { tr("Wyjmij kartę i włóż ją do komputera. Pojawi się dysk SOL.") }
                                else { tr("Odłącz zasilanie, wyjmij kartę i włóż ją do komputera. Pojawi się dysk SOL.") },
                            last,
                        ],
                    );
                    foot(t, tr("Kartę wyjmuj tylko po wyłączeniu. W uśpieniu konsola nadal z niej korzysta."));
                });
            },
            |t| illo(t, "", css().w(720.0), if s.handheld { "tsp-sd" } else { "sd-card" }),
        );
    };
    setup(t, s, games_step(s), body, |t| {
        hint(t, &[Btn::A], tr("Wyłącz konsolę"));
        hint(t, &[Btn::B], "Wstecz");
    });
}

/// Powering off, for the card to come out (games-sd-off) or from Settings
/// (power-off): what to do once the screen goes dark.
fn sd_off(t: &mut Tree, s: &State, then: &str) {
    let body = |t: &mut Tree| {
        center(t, |t| {
            ic(t, "power", Tone::None, true, css().mb(S6));
            t.text("h-l", h_l(), tr("Wyłączam konsolę"));
            center_lead(t, then);
            loadbar(t, css().mt(S7), s.timer_share());
        });
    };
    setup(t, s, None, body, |_| {});
}

/// Powering off on an empty battery (handheld::empty_off): why, and what to do before the next start.
fn empty(t: &mut Tree, s: &State) {
    let body = |t: &mut Tree| {
        center(t, |t| {
            ic(t, "power", Tone::Accent, true, css().mb(S6));
            t.text("h-l", h_l(), tr("Bateria jest pusta"));
            center_lead(t, tr("Konsola zapisze wszystko i się wyłączy. Podłącz ładowarkę, zanim włączysz ją znowu."));
            loadbar(t, css().mt(S7), s.timer_share());
        });
    };
    setup(t, s, None, body, |_| {});
}

/// Counting the games on the disk or the card that came back; a pulled
/// cable first has the disk checked, which the line under the title says.
fn games_scan(t: &mut Tree, s: &State) {
    let body = |t: &mut Tree| {
        center(t, |t| {
            t.text("h-l", h_l(), tr("Szukam gier"));
            if s.scan_fsck {
                center_lead(t, tr("Kabel wyciągnięto bez wysunięcia dysku. Najpierw sprawdzam dysk, potem szukam gier."));
            }
            t.text("scan-n", css().mt(S7).fs(T_XL).fw(700.0).tnum(), &s.scan_count.to_string());
            center_lead(t, tr("znalezione gry"));
            let share = (s.scan_count as f32 / model::total() as f32 * 100.0).round() / 100.0;
            loadbar(t, css().mt(S7), share);
        });
    };
    setup(t, s, games_step(s), body, |_| {});
}

fn games_done(t: &mut Tree, s: &State) {
    if model::total() == 0 {
        return no_games_found(t, s);
    }
    let body = |t: &mut Tree| {
        t.el("", css(), |t| {
            t.text("h-l", h_l(), &trf("Znaleziono {0}", &[&gier(model::total())]));
            let cols = vec![taffy::prelude::fr(1.0), taffy::prelude::fr(1.0)];
            let found = css().grid().cols(cols).gap2(0.0, S7).mt(S7).max_w(MEASURE_L).pad(S2, S6).r(R_PANEL).bg(SURFACE);
            t.el("found", found, |t| {
                let shown = model::shown_systems();
                for (i, sys) in shown.iter().enumerate() {
                    let mut li = css().flex().center().justify(JustifyContent::SPACE_BETWEEN).gap(S5).h(H_L).fs(T_S);
                    if i + 2 < shown.len() {
                        li = li.border_bottom(2.0, HAIR);
                    }
                    t.el("", li, |t| {
                        t.text("", css(), sys.name);
                        t.el("", css().flex().center().gap(S3).color(TEXT_3).tnum(), |t| {
                            t.text("", css(), &model::games_of(sys.id).len().to_string());
                        });
                    });
                }
            });
        });
    };
    setup(t, s, games_step(s), body, |t| hint(t, &[Btn::A], if s.setup_done { "Gotowe" } else { tr("Zakończ konfigurację") }));
}

/// The disk or the card came back with no game the console takes: where
/// games go, the folders beside it, and A back to the ways of adding them.
fn no_games_found(t: &mut Tree, s: &State) {
    let body = |t: &mut Tree| {
        split(
            t,
            |t| {
                t.el("", css(), |t| {
                    t.text("h-l", h_l(), tr("Nie znalazłem gier"));
                    let why = tr("Gry leżą w folderach konsol na dysku SOL, a „Jak dodać gry.txt” mówi, jakie pliki pasują do której konsoli. Plik w złym folderze albo w innym formacie konsola pomija.");
                    t.text("lead", lead(), why);
                });
            },
            tree,
        );
    };
    setup(t, s, games_step(s), body, |t| hint(t, &[Btn::A], tr("Spróbuj jeszcze raz")));
}

/// The buttons of the first run's screens (their input() in SCREENS); true
/// when the press did something. The screens before a pad has no input.
pub fn input(s: &mut State, a: Action) -> bool {
    let vertical = |s: &mut State, n: usize| match a {
        Action::Up => s.focus = s.focus.saturating_sub(1),
        _ => s.focus = (s.focus + 1).min(n - 1),
    };
    match (s.screen, a) {
        // Paired from Settings: back there; on the first run, on to the language.
        (Screen::PairDone, Action::Accept) if s.pair_settings => crate::screens::settings::pairing_closed(s),
        (Screen::PairDone, Action::Accept) => go(s, Screen::Lang),
        // Holding the Xbox button puts the console to sleep, even here.
        (Screen::PairDone, Action::GuideHold) => return false,
        (Screen::PairDone, _) => {
            let names = &DONE[usize::from(s.en())].names;
            let key = match a {
                Action::Back => "b",
                Action::X => "x",
                Action::Y => "y",
                Action::PrevTab => "lb",
                Action::NextTab => "rb",
                Action::PrevPage => "lt",
                Action::NextPage => "rt",
                Action::View => "view",
                Action::Menu => "menu",
                Action::Guide => "guide",
                _ => "dir",
            };
            s.wrong_btn = names.iter().find(|(k, _)| *k == key).map(|(_, name)| (*name).to_owned());
        }
        (Screen::Lang, Action::Up | Action::Down) => s.focus = usize::from(a == Action::Down),
        (Screen::Lang, Action::Accept) => {
            s.lang_chosen = true;
            s.set_setting("system.lang", s.focus);
            // A handheld's screen is all its own: no edges to fit.
            go(s, if s.handheld { Screen::Sleep } else { Screen::Edges });
        }
        (Screen::Lang, Action::Back) => {}
        (Screen::Edges, Action::Up | Action::Down) => s.focus = usize::from(a == Action::Down),
        (Screen::Edges, Action::Accept) => go(s, if s.focus == 0 { Screen::Sleep } else { Screen::EdgesFit }),
        (Screen::Edges, Action::Back) => go(s, Screen::Lang),
        (Screen::EdgesFit, Action::Left | Action::Down | Action::Right | Action::Up) => {
            let step = if matches!(a, Action::Left | Action::Down) { -0.5 } else { 0.5 };
            s.cal_draft = (s.cal_draft + step).clamp(84.0, 100.0);
        }
        (Screen::EdgesFit, Action::Accept) => {
            s.cal = s.cal_draft;
            let size = trf("Obraz: {0} %", &[&fmt(s.cal)]);
            s.toast(Art::Icon("check"), tr("Zapisano"), &size, model::Tone::Plain);
            // Opened from Settings › Obraz, back to its row; in the first run, on to sleep.
            if s.setup_done {
                crate::screens::network::back_to_settings(s, "Obraz", edges_row());
            } else {
                go(s, Screen::Sleep);
            }
        }
        (Screen::EdgesFit, Action::Back) if s.setup_done => crate::screens::network::back_to_settings(s, "Obraz", edges_row()),
        (Screen::EdgesFit, Action::Back) => go(s, Screen::Edges),
        (Screen::Sleep, Action::Accept) => go(s, Screen::Games),
        (Screen::Sleep, Action::Back) => go(s, if s.handheld { Screen::Lang } else { Screen::Edges }),
        (Screen::Games, Action::Up | Action::Down) => vertical(s, ways(s).len()),
        (Screen::Games, Action::Accept) => match ways(s).get(s.focus).copied().unwrap_or(Way::Later) {
            Way::Usb => go(s, Screen::GamesUsbWait),
            Way::Sd => go(s, Screen::GamesSd),
            Way::Web => go(s, Screen::Webpanel),
            Way::Later if s.setup_done => go(s, Screen::Home),
            Way::Later => finish_setup(s, true),
        },
        (Screen::Games, Action::Back) => go(s, if s.setup_done { Screen::Home } else { Screen::Sleep }),
        (Screen::GamesUsbWait, Action::Back) => go(s, Screen::Games),
        // The drive is still in the computer: it has to be ejected there first. The
        // Xbox button too, as the system menu and sleep would leave the screen.
        (Screen::GamesUsb, Action::Accept | Action::Back | Action::Guide | Action::GuideHold) => {
            s.toast(Art::Icon("drive"), tr("Najpierw wysuń dysk"), tr("W komputerze: Wysuń SOL"), model::Tone::Accent);
        }
        // The console's own powers off as the screen says, synced first, as Wyłącz całkowicie does
        // (App::passed): the card is pulled once the screen goes dark.
        (Screen::GamesSd, Action::Accept) => {
            go(s, Screen::GamesSdOff);
            if s.console {
                s.power = Some(model::Power::Off);
            }
        }
        (Screen::GamesSd, Action::Back) => go(s, Screen::Games),
        // None found: back to the ways of adding them, not to an empty Start.
        (Screen::GamesDone, Action::Accept) if model::total() == 0 => go(s, Screen::Games),
        (Screen::GamesDone, Action::Accept) => {
            if s.setup_done {
                s.empty = false;
                go(s, Screen::Home);
            } else {
                finish_setup(s, false);
            }
        }
        _ => return false,
    }
    true
}

/// The setup is done: Start, with the games found (or none yet). Later, on
/// the mockup, means none added yet; the console's own counts its card, as
/// games may have come through the WebUI meanwhile.
pub fn finish_setup(s: &mut State, later: bool) {
    s.setup_done = true;
    s.setup_step = None;
    s.empty = model::total() == 0 || (later && !s.console);
    s.history = false;
    s.home_idx = 0;
    go(s, Screen::Home);
}

/// The pad is paired: its first screen, or back to Start if it was lost.
pub fn pair_ok(s: &mut State) {
    s.paired = true;
    s.pad_on = true;
    s.pair_error = false;
    s.pair_dim = false;
    s.pair_hints = false;
    // A pad paired again after setup (it lost its bond, or none came back): Start, said once; the pad
    // may have connected first and taken it there already (pad-back).
    if s.lost || (s.setup_done && !s.pair_settings) {
        s.lost = false;
        if s.screen != Screen::Home {
            go(s, Screen::Home);
            let who = crate::screens::players::who(s, crate::screens::players::paired_player(s) - 1);
            s.toast(Art::Icon("pad"), tr("Pad połączony"), &who, model::Tone::Plain);
        }
    } else {
        go(s, Screen::PairDone);
    }
}

/// What a timer does when it runs out.
pub fn then(s: &mut State, then: Then) {
    match then {
        Then::Boot => {
            s.first_boot = false;
            let next = s.after_boot.take().unwrap_or(Screen::Home);
            go(s, next);
            if next == Screen::Pair && s.console && s.pad_on && s.seats.iter().any(Option::is_some) {
                pair_ok(s);
            }
        }
        Then::Paired => pair_ok(s),
        Then::Off => go(s, Screen::Off),
        Then::Joined => crate::screens::network::joined(s),
        // Thirteen more games every 100 ms; 700 ms on the last count, then what was found.
        Then::Scan => {
            s.scan_count = (s.scan_count + 13).min(model::total());
            let (wait, then) = if s.scan_count < model::total() { (0.1, Then::Scan) } else { (0.7, Then::Scanned) };
            s.timer = Some((wait, wait, then));
        }
        Then::Scanned => go(s, Screen::GamesDone),
        Then::Launched => {
            let launched = s.launch;
            // On the console, the game itself: the frame loop hands the
            // display to the game host, and this screen stays until it ends.
            if let Some(l) = launched
                && s.host
                && let Some(file) = model::file_of(l.sys, l.title)
            {
                let letters = s.setting("pad.buttons") == Some(1);
                // Its Quick Resume (unless Settings turn it off), a state picked on its page,
                // or its cartridge's save alone.
                let supported = model::supports_states(l.sys);
                let states = supported && !crate::screens::ingame::hard(s);
                let quick_resume = supported && s.setting("saves.quick-resume") != Some(0);
                let start = match (l.state.filter(|_| supported), l.qr && quick_resume) {
                    (Some(n), _) => model::Start::State(n),
                    (None, true) => model::Start::Resume,
                    (None, false) => model::Start::Fresh,
                };
                let (scale, aspect, background) = s.picture();
                let shader = model::SHADERS[s.setting("video.shader").unwrap_or(0).min(3)].0;
                let file = file.to_owned();
                let (sys, title, edges, pal_60) = (l.sys, l.title, s.cal, s.setting("video.pal") == Some(1));
                let rumble = s.setting("pad.rumble") != Some(0);
                let sleep_after = crate::screens::sleep_after(s).map(|after| after as u32);
                let players = model::game(sys, title).map_or(0, |g| g.players);
                let (perf, english) = (s.setting("video.perf") == Some(1), s.setting("system.lang") == Some(1));
                let ra_notify = s.setting("ra.notify") != Some(0);
                let play = model::Play {
                    sys, title, file, letters, start, scale, aspect, background, shader, edges, quick_resume, pal_60, rumble,
                    sleep_after, players, perf, english, states, ra_notify,
                };
                // Each start at the game's own speed: the host starts so, and the menu says so.
                s.speed = 0;
                s.play = Some(play);
                return;
            }
            // Without one, the game's frame stands still, with its menu under the Xbox button.
            match launched {
                Some(l) => crate::screens::ingame::play(s, l),
                None => go(s, Screen::Home),
            }
        }
    }
}
