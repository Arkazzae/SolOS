//! The screens that need the network (SCREENS wifi, webpanel, cloud-link and
//! ra-login in makieta.js): choosing a Wi-Fi network and typing its password
//! on the on-screen keyboard, the web panel with its address, QR and code,
//! linking the own cloud on Cloudflare and logging in to RetroAchievements,
//! both typed on a phone through the web panel. Without a saved network
//! each starts by joining one. They sit in the setup's frame.

use crate::batch::Rgba;
use crate::input::Action;
use crate::model::{
    self, Art, Cec, Kb, Later, NetAsk, PANEL_FILES, Panel, PanelState, RaTyping, Screen, State,
    Tone as Toned, WifiStep, tr, trf,
};
use crate::net::{Heard, Status, Web};
use crate::screens::common::*;
use crate::screens::setup::{center, center_lead, seeking, setup, split_as};
use crate::screens::keyboard::{self, Out};
use crate::screens::{Then, go};
use crate::ui::*;

pub fn build(t: &mut Tree, s: &State) {
    match s.screen {
        Screen::Wifi => wifi(t, s),
        Screen::Webpanel => webpanel(t, s),
        Screen::CloudLink => cloud_link(t, s),
        Screen::RaLogin => ra_login(t, s),
        _ => {}
    }
}

/// Opens the networks, to come back to a screen once joined (openWifi).
pub fn open_wifi(s: &mut State, back: Screen) {
    s.wifi_back = back;
    s.wifi_step = WifiStep::List;
    s.wifi_sel = 0;
    s.wifi_pass.clear();
    s.kb = Kb::default();
    // The console's own networks: none until its scan finds them.
    if s.net {
        s.networks.clear();
        s.wifi_scan = true;
        s.net_asks.push(NetAsk::Scan);
    }
    go(s, Screen::Wifi);
}

/// The web panel closed: back where it was opened (closePanel), its
/// settings row in focus, Start, or the step of the games on the WebUI.
fn panel_closed(s: &mut State) {
    s.panel = None;
    let back = s.panel_back;
    back_from(s, back);
    if back == Screen::Games {
        crate::screens::setup::focus_webui(s);
    }
}

/// Back on the screen a network screen was opened from (backFrom): Settings
/// on the row it was opened from, not their list.
fn back_from(s: &mut State, back: Screen) {
    go(s, back);
    s.in_page = back == Screen::Settings;
}

/// Back to a settings page, its row in focus, after a screen it opened
/// (backToSettings).
pub(crate) fn back_to_settings(s: &mut State, page: &str, opt: usize) {
    go(s, Screen::Settings);
    s.set_idx = crate::model::settings(s).iter().position(|c| c.name == page).unwrap_or(0);
    s.in_page = true;
    s.set_opt = opt;
}

/// The A and B hints of a screen that needs a network first.
fn wifi_first_hints(t: &mut Tree) {
    hint(t, &[Btn::A], tr("Połącz z Wi-Fi"));
    hint(t, &[Btn::B], "Wstecz");
}

/// The note that the console has no network yet.
fn wifi_first_tip(t: &mut Tree, icon: &str) {
    let rest = tr(" Konsola nie jest jeszcze połączona z żadną siecią. Wybierzesz ją i wpiszesz hasło padem.");
    tip(t, "tip", icon, Tone::None, &[(tr("Najpierw Wi-Fi."), bold()), (rest, None)], css());
}

/// A screen that needs the network, before one is saved (wifiFirst).
fn wifi_first(t: &mut Tree, s: &State, title: &str, lead_text: &str) {
    let body = |t: &mut Tree| {
        center(t, |t| {
            ic(t, "wifiOff", Tone::None, true, css().mb(S6));
            t.text("h-l", h_l(), title);
            center_lead(t, lead_text);
            wifi_first_tip(t, "wifi");
        });
    };
    setup(t, s, None, body, wifi_first_hints);
}

fn wifi(t: &mut Tree, s: &State) {
    let net = s.networks.get(s.wifi_sel).map_or("", |n| &n.name[..]);
    match s.wifi_step {
        WifiStep::Join => {
            let body = |t: &mut Tree| {
                center(t, |t| {
                    ic(t, "wifi", Tone::None, true, css().mb(S6));
                    t.text("h-l", h_l(), &trf("Łączę z siecią {0}", &[net]));
                    // The bar fills in 1.8 s; the network is joined 0.1 s later. The
                    // console's own takes as long as the network does: two thirds in 5 s.
                    let share = s.timer.map_or(0.0, |(left, total, _)| {
                        if s.net { 1.0 - (-(total - left) / 5.0).exp() } else { (total - left) / 1.8 }
                    });
                    loadbar(t, css().mt(S7), share);
                });
            };
            setup(t, s, None, body, |t| hint(t, &[Btn::B], "Anuluj"));
        }
        WifiStep::List => {
            let signal = ["", tr("Słaby sygnał"), tr("Dobry sygnał"), tr("Bardzo dobry sygnał")];
            let lock = |open: bool| if open { "otwarta" } else { "zabezpieczona" };
            // The network joined and the one kept say so before their signal.
            let sub = |n: &model::Network| match (is_joined(s, n), n.saved) {
                (true, _) => format!("{} · {}", tr("Połączono"), signal[n.bars]),
                (false, true) => format!("{} · {}", tr("Zapisana"), signal[n.bars]),
                _ => format!("{} · {}", signal[n.bars], lock(n.open)),
            };
            let subs: Vec<String> = s.networks.iter().map(sub).collect();
            let rows: Vec<(&str, &str, Option<(&str, Tone)>)> =
                s.networks.iter().zip(&subs).map(|(n, sub)| (&n.name[..], &sub[..], Some(("wifi", Tone::None)))).collect();
            let body = |t: &mut Tree| {
                t.el("wifi-list", css().w(1100.0).ml_auto().mr_auto(), |t| {
                    t.text("h-l", h_l(), tr("Wybierz sieć Wi-Fi"));
                    t.text("lead", lead(), tr("Konsola łączy się tylko wtedy, gdy jest potrzebna: WebUI, okładki, aktualizacje."));
                    if s.wifi_scan {
                        seeking(t, s, tr("Szukam sieci"));
                    } else {
                        opts(t, css().mt(S7), &rows, s.wifi_sel);
                    }
                });
            };
            setup(t, s, None, body, |t| {
                hint(t, &[Btn::A], "Wybierz");
                hint(t, &[Btn::B], "Wstecz");
            });
        }
        WifiStep::Pass => {
            let body = |t: &mut Tree| {
                t.el("wifi-pass", css().col().center(), |t| {
                    t.text("h-l", h_l(), &trf("Hasło do sieci {0}", &[net]));
                    keyboard::field(t, &s.kb, &s.wifi_pass, true);
                    keyboard::keys(t, &s.kb, "Połącz", true);
                });
            };
            setup(t, s, None, body, |t| keyboard::hints(t, "Połącz"));
        }
    }
}

/// The card with what to open on another device: the QR (on the console's
/// own panel), the address, the code; a note under them (.panel-card).
fn panel_card(t: &mut Tree, qr: bool, url: &str, ip: Option<&str>, code: &str, note: &str, art: Option<&(String, u32)>) {
    let cols = if qr {
        vec![taffy::prelude::length(232.0), taffy::prelude::fr(1.0)]
    } else {
        vec![taffy::prelude::minmax(taffy::prelude::length(0.0), taffy::prelude::fr(1.0))]
    };
    let class = if qr { "panel-card" } else { "panel-card panel-card-code" };
    let card = css().grid().cols(cols).gap(S6).items(AlignItems::START).pad(S7, S7).r(R_PANEL).bg(SURFACE);
    t.el(class, card, |t| {
        if qr {
            // The SVG's light square, its corners rounded 1.5 modules of 29, two modules round the code.
            t.el("panel-qr", css().rigid().size(232.0, 232.0), |t| {
                t.el("", css().size(232.0, 232.0).pad(16.0, 16.0).r(12.0).bg(Rgba::hex(0xfafaf8)), |t| match art {
                    // The console's own, as large as whole pixels a module allow, centred.
                    Some((path, side)) => t.el("", css().size(200.0, 200.0).grid().place_center(), |t| {
                        let side = *side as f32;
                        let picture = Picture { path: path.clone(), fit: Fit::Fill, shrink: None };
                        t.picture("", css().size(side, side), picture);
                    }),
                    None => t.icon("", css().color(Rgba::hex(0x0a0a0c)), "qrSol", 200),
                });
            });
        }
        t.el("", css(), |t| {
            let eyebrow = || css().fs(T_XS).fw(700.0).color(TEXT_2);
            t.text("eyebrow", eyebrow(), "Adres");
            t.text("panel-url", css().mt(S1).fs(T_L).fw(700.0).ls(-0.01).lh(1.1), url);
            if let Some(ip) = ip {
                t.text("panel-ip", css().mb(S5).fs(T_XS).color(TEXT_2), &format!("albo {ip}"));
            }
            t.text("eyebrow", eyebrow(), "Kod");
            t.el("panel-code", css().flex().gap(S2).mt(S2), |t| {
                for c in code.chars() {
                    if c == '-' {
                        t.leaf("", css().align_self(AlignSelf::CENTER).size(S4, 4.0).r(2.0).bg(TEXT_3));
                    } else {
                        let digit = css().grid().place_center().size(64.0, 80.0).r(R_CONTROL).bg(SURFACE_2);
                        t.text("", digit.fs(T_L).fw(700.0).tnum(), &c.to_string());
                    }
                }
            });
        });
        t.text("panel-note", css().span_cols().mt(S2).fs(T_XS).color(TEXT_2), note);
    });
}

/// The text column of a panel screen: its title, lead, steps and status.
fn panel_text(t: &mut Tree, title: &str, lead_text: &str, list: &[&str], status: impl FnOnce(&mut Tree)) {
    t.el("", css(), |t| {
        t.text("h-l", h_l(), title);
        t.text("lead", lead(), lead_text);
        steps(t, list);
        status(t);
    });
}

fn webpanel(t: &mut Tree, s: &State) {
    let Some(net) = &s.wifi_net else {
        let body = |t: &mut Tree| {
            split_as(
                t,
                "split split-panel",
                |t| {
                    t.el("", css(), |t| {
                        t.text("h-l", h_l(), tr("WebUI konsoli"));
                        // What the console's own page does: games, the library, the cloud.
                        let what = if s.console {
                            tr("Gry, biblioteka i chmura z przeglądarki na komputerze albo telefonie, w sieci domowej.")
                        } else {
                            tr("Gry, okładki i opisy z przeglądarki na komputerze albo telefonie, w sieci domowej.")
                        };
                        t.text("lead", lead(), what);
                        wifi_first_tip(t, "wifiOff");
                    });
                },
                |t| illo(t, "", css().w(720.0), crate::screens::home::own_picture(s, "webui")),
            );
        };
        setup(t, s, None, body, wifi_first_hints);
        return;
    };
    let panel = s.panel.clone().unwrap_or_else(Panel::new);
    let same = trf("Komputer albo telefon w tej samej sieci: {0}.", &[net]);
    let body = |t: &mut Tree| {
        split_as(
            t,
            "split split-panel",
            |t| {
                let lead_text = if s.console {
                    tr("Wgrywaj gry, ukrywaj i usuwaj je, ustaw chmurę i aktualizację. Konsola w tym czasie działa normalnie.")
                } else {
                    tr("Wgrywaj gry, poprawiaj okładki i opisy. Konsola w tym czasie działa normalnie.")
                };
                let list = [same.as_str(), tr("Zeskanuj kod QR albo otwórz adres obok."), tr("Wpisz kod z tego ekranu.")];
                panel_text(t, tr("WebUI konsoli"), lead_text, &list, |t| {
                    let status = |t: &mut Tree, icon: &str, text: &str| {
                        t.el("pair-status", css().flex().center().gap(S5).mt(S7).fs(T_S), |t| {
                            t.icon("", css(), icon, I_L);
                            t.text("", css(), text);
                        });
                    };
                    match panel.state {
                        PanelState::Wait => seeking(t, s, tr("Czekam na przeglądarkę")),
                        PanelState::Client => status(t, "check", &format!("Otwarte: {}", panel.client)),
                        PanelState::Upload => {
                            let file = match &panel.file[..] {
                                "" => PANEL_FILES[panel.done.min(PANEL_FILES.len() - 1)].0,
                                file => file,
                            };
                            let (n, all) = ((panel.done + 1).to_string(), panel.total.to_string());
                            status(t, "upload", &trf("Wgrywam {0} z {1}: {2}", &[&n, &all, file]));
                            // A bar of a share is as wide as its whole percent.
                            loadbar_w(t, css().mt(S5), (panel.p * 100.0).round() as f32 / 100.0, 560.0);
                        }
                    }
                });
            },
            |t| {
                let note = tr("WebUI działa, dopóki ten ekran jest otwarty. Kod zmienia się przy każdym otwarciu.");
                let ip = (!panel.ip.is_empty()).then_some(&panel.ip[..]);
                panel_card(t, true, "sol.local", ip, &panel.code, note, panel.qr.as_ref());
            },
        );
    };
    setup(t, s, None, body, |t| hint(t, &[Btn::B], tr("Wyłącz WebUI")));
}

fn cloud_link(t: &mut Tree, s: &State) {
    let Some(net) = &s.wifi_net else {
        let lead_text = tr("Kopia zapisów we własnej chmurze na Cloudflare albo na serwerze w sieci domowej.");
        wifi_first(t, s, tr("Chmura na zapisy"), lead_text);
        return;
    };
    let same = trf("Telefon albo komputer w tej samej sieci: {0}.", &[net]);
    let body = |t: &mut Tree| {
        split_as(
            t,
            "split split-panel",
            |t| {
                let lead_text = tr("Własna chmura na koncie Cloudflare: darmowy Worker i miejsce w R2. Adres i token wpiszesz na telefonie, nie padem.");
                let list = [
                    same.as_str(),
                    tr("Zeskanuj kod QR albo otwórz adres obok i wpisz kod z ekranu."),
                    tr("Wpisz adres chmury i token. Bez chmury? Strona wdroży ją jednym kliknięciem."),
                ];
                panel_text(t, tr("Chmura na Cloudflare"), lead_text, &list, |t| seeking(t, s, tr("Czekam na adres i token")));
            },
            |t| {
                // The console's own panel, with its code: the cloud is linked on its Konsola page.
                match s.panel.as_ref().filter(|_| s.net) {
                    Some(p) => {
                        let note = tr("Konsola sprawdzi adres i token, zanim je zapisze. Strona działa, dopóki ten ekran jest otwarty.");
                        let ip = (!p.ip.is_empty()).then_some(&p.ip[..]);
                        panel_card(t, true, "sol.local", ip, &p.code, note, p.qr.as_ref());
                    }
                    None => {
                        let note = tr("Wolisz serwer w domu? Folder w sieci domowej (NAS, WebDAV albo SMB) ustawisz na tej samej stronie.");
                        panel_card(t, true, "sol.local", Some("192.168.1.42"), "2964", note, None);
                    }
                }
            },
        );
    };
    setup(t, s, None, body, |t| hint(t, &[Btn::B], "Wstecz"));
}

fn ra_login(t: &mut Tree, s: &State) {
    let Some(net) = &s.wifi_net else {
        let lead_text = tr("Logowanie potrzebuje sieci. Potem gry zbierają osiągnięcia także bez niej.");
        wifi_first(t, s, "RetroAchievements", lead_text);
        return;
    };
    // Typed with the pad: the name, then the password in dots; then logging in.
    match s.ra_typing {
        RaTyping::User | RaTyping::Pass => {
            let pass = s.ra_typing == RaTyping::Pass;
            let done = if pass { "Zaloguj" } else { "Dalej" };
            let body = |t: &mut Tree| {
                t.el("ra-type", css().col().center(), |t| {
                    let head = if pass { trf("Hasło do konta {0}", &[&s.ra_user]) } else { tr("Login RetroAchievements").into() };
                    t.text("h-l", h_l(), &head);
                    keyboard::field(t, &s.kb, if pass { &s.ra_pass } else { &s.ra_user }, pass);
                    keyboard::keys(t, &s.kb, done, pass);
                });
            };
            setup(t, s, None, body, |t| keyboard::hints(t, done));
            return;
        }
        RaTyping::Wait => {
            let body = |t: &mut Tree| center(t, |t| seeking(t, s, tr("Loguję do RetroAchievements")));
            setup(t, s, None, body, |_| {});
            return;
        }
        RaTyping::Off => {}
    }
    let same = trf("Telefon albo komputer w tej samej sieci: {0}.", &[net]);
    let body = |t: &mut Tree| {
        split_as(
            t,
            "split split-panel",
            |t| {
                let lead_text = tr("Zaloguj się kontem z retroachievements.org. Login i hasło wpiszesz na telefonie albo padem na klawiaturze ekranowej.");
                let list = [
                    same.as_str(),
                    tr("Zeskanuj kod QR albo otwórz adres obok."),
                    tr("Wpisz kod z ekranu, potem login i hasło RetroAchievements."),
                ];
                panel_text(t, "RetroAchievements", lead_text, &list, |t| seeking(t, s, tr("Czekam na logowanie")));
            },
            |t| {
                let note = tr("Konsola zapisze tylko token logowania. Hasło nie trafia na kartę.");
                // The console's own panel, with its code: the login form is on its Konsola page.
                match s.panel.as_ref().filter(|_| s.net) {
                    Some(p) => {
                        let ip = (!p.ip.is_empty()).then_some(&p.ip[..]);
                        panel_card(t, true, "sol.local", ip, &p.code, note, p.qr.as_ref());
                    }
                    None => panel_card(t, true, "sol.local", Some("192.168.1.42"), "7305", note, None),
                }
            },
        );
    };
    setup(t, s, None, body, |t| {
        hint(t, &[Btn::X], tr("Wpisz padem"));
        hint(t, &[Btn::B], "Wstecz");
    });
}

/// The network screens' buttons; true when the press did something.
pub fn input(s: &mut State, a: Action) -> bool {
    match s.screen {
        Screen::Wifi => wifi_input(s, a),
        Screen::Webpanel if s.wifi_net.is_none() => match a {
            Action::Accept => {
                open_wifi(s, Screen::Webpanel);
                true
            }
            Action::Back => {
                panel_closed(s);
                true
            }
            _ => false,
        },
        Screen::Webpanel => {
            if a != Action::Back {
                return false;
            }
            s.wifi = false;
            panel_closed(s);
            // The console's own Wi-Fi stays joined: only the page is gone.
            let sub = if s.net { tr("Przeglądarka nie ma już dostępu") } else { tr("Wi-Fi rozłączone, pad bez zakłóceń") };
            s.toast(Art::Icon("wifiOff"), tr("WebUI wyłączone"), sub, Toned::Plain);
            true
        }
        Screen::RaLogin if matches!(s.ra_typing, RaTyping::User | RaTyping::Pass) => {
            let pass = s.ra_typing == RaTyping::Pass;
            let text = if pass { &mut s.ra_pass } else { &mut s.ra_user };
            match keyboard::input(&mut s.kb, text, a, pass) {
                Out::Done if !pass && s.ra_user.trim().is_empty() => {
                    s.toast(Art::Icon("warn"), tr("Wpisz login"), tr("Najpierw login, potem hasło"), Toned::Accent)
                }
                Out::Done if !pass => {
                    s.ra_typing = RaTyping::Pass;
                    s.kb = Kb::default();
                }
                Out::Done if s.ra_pass.is_empty() => {}
                Out::Done => ra_log_in(s),
                Out::Back if pass => {
                    s.ra_pass.clear();
                    s.ra_typing = RaTyping::User;
                    s.kb = Kb::default();
                }
                Out::Back => s.ra_typing = RaTyping::Off,
                Out::Taken => {}
                Out::Ignored => return false,
            }
            true
        }
        // Logging in: what sold answers decides where it goes.
        Screen::RaLogin if s.ra_typing == RaTyping::Wait => true,
        Screen::CloudLink | Screen::RaLogin => {
            let cloud = s.screen == Screen::CloudLink;
            match a {
                Action::Accept if s.wifi_net.is_none() => {
                    let back = s.screen;
                    open_wifi(s, back);
                }
                // The login with the pad, on the on-screen keyboard: the name, then the password.
                Action::X if !cloud && s.wifi_net.is_some() => {
                    s.ra_typing = RaTyping::User;
                    (s.ra_user, s.ra_pass) = (String::new(), String::new());
                    s.kb = Kb::default();
                }
                Action::Back if !cloud && s.ra_from_game => {
                    s.wifi = false;
                    ra_back(s);
                }
                Action::Back => {
                    s.wifi = false;
                    let (page, row) = if cloud { (tr("Zapisy i chmura"), 1) } else { ("RetroAchievements", 0) };
                    back_to_settings(s, page, row);
                }
                _ => return false,
            }
            true
        }
        _ => false,
    }
}

fn wifi_input(s: &mut State, a: Action) -> bool {
    match s.wifi_step {
        // B gives up joining: back to the password, kept to be put right (to the networks for an
        // open one). The console's own join is told to stop in sold, which puts the network back, and
        // the status asked shows where the console is.
        WifiStep::Join if a == Action::Back => {
            s.timer = None;
            let open = s.networks.get(s.wifi_sel).is_some_and(|n| n.open);
            s.wifi_step = if open { WifiStep::List } else { WifiStep::Pass };
            if s.net {
                // sold's join is stopped, so that no other runs beside it nor ends the next attempt.
                s.net_asks.push(NetAsk::GiveUpJoin);
                s.net_asks.push(NetAsk::Status);
            }
            return true;
        }
        WifiStep::Join => return true,
        WifiStep::List => {
            // Nothing to choose while the scan looks.
            if s.wifi_scan && a != Action::Back {
                return true;
            }
            match a {
                Action::Up => s.wifi_sel = s.wifi_sel.saturating_sub(1),
                Action::Down => s.wifi_sel = (s.wifi_sel + 1).min(s.networks.len().saturating_sub(1)),
                // The network joined already: nothing to type, back as when it was joined.
                Action::Accept if s.networks.get(s.wifi_sel).is_some_and(|n| is_joined(s, n)) => joined(s),
                // An open one, or the one kept, joined again with its own password.
                Action::Accept if s.networks.get(s.wifi_sel).is_some_and(|n| n.open || n.saved) => {
                    s.wifi_pass.clear();
                    joining(s);
                }
                Action::Accept if !s.networks.is_empty() => {
                    s.wifi_step = WifiStep::Pass;
                    s.wifi_pass.clear();
                    s.kb = Kb::default();
                }
                Action::Back => {
                    let back = s.wifi_back;
                    back_from(s, back);
                }
                _ => return false,
            }
            return true;
        }
        WifiStep::Pass => {}
    }
    match keyboard::input(&mut s.kb, &mut s.wifi_pass, a, true) {
        Out::Done => join(s),
        Out::Back => s.wifi_step = WifiStep::List,
        Out::Taken => {}
        Out::Ignored => return false,
    }
    true
}

/// Whether a network is the one the console is on (sold wifi status's, with an address).
fn is_joined(s: &State, n: &model::Network) -> bool {
    s.wifi_ip.is_some() && s.wifi_net.as_deref() == Some(n.name.as_str())
}

/// Joins the network, if the password can be one (wifiJoin): Wi-Fi asks
/// for eight characters at least.
fn join(s: &mut State) {
    if s.wifi_pass.chars().count() < 8 {
        s.toast(Art::Icon("warn"), tr("Hasło jest za krótkie"), tr("Wi-Fi wymaga co najmniej 8 znaków"), Toned::Danger);
        return;
    }
    joining(s);
}

/// Joining the network in focus, with the password typed: the console's
/// own answers when its Wi-Fi has (heard), sold giving up after 45 s.
fn joining(s: &mut State) {
    s.wifi_step = WifiStep::Join;
    if !s.net {
        s.timer = Some((1.9, 1.9, Then::Joined));
        return;
    }
    let Some(net) = s.networks.get(s.wifi_sel).map(|n| n.name.clone()) else {
        s.wifi_step = WifiStep::List;
        return;
    };
    let pass = (!s.wifi_pass.is_empty()).then(|| s.wifi_pass.clone());
    s.net_asks.push(NetAsk::Join(net, pass));
    // It takes the console's network's place.
    (s.wifi_net, s.wifi_ip) = (None, None);
    s.timer = Some((60.0, 60.0, Then::Joined));
}

/// The network in focus is joined: saved, and back to the screen that needed it.
/// The console's own, when sold has not answered in a minute, is not.
pub fn joined(s: &mut State) {
    if s.net && s.wifi_ip.is_none() {
        failed(s, "timeout");
        return;
    }
    // The list is empty while a scan runs, and a join may outlive the screen it was started on.
    match s.networks.get(s.wifi_sel).map(|n| n.name.clone()) {
        Some(net) => joined_to(s, net),
        None => failed(s, "timeout"),
    }
}

/// The network named is joined, and it is the one this screen waits for.
fn joined_to(s: &mut State, net: String) {
    s.wifi_net = Some(net.clone());
    let back = s.wifi_back;
    back_from(s, back);
    s.toast(Art::Icon("wifi"), &trf("Połączono z siecią {0}", &[&net]), tr("Sieć zapisana"), Toned::Plain);
}

/// Joining did not work: why, and back to the password when it was wrong,
/// else to the networks, looked for again.
fn failed(s: &mut State, why: &str) {
    s.timer = None;
    let net = s.networks.get(s.wifi_sel).map_or(String::new(), |n| n.name.clone());
    let (title, sub) = match why {
        "wrong-password" => (trf("Złe hasło do sieci {0}", &[&net]), tr("Sprawdź wielkie i małe litery")),
        "bad-password" => (tr("Hasło jest za długie").into(), tr("Wi-Fi przyjmuje od 8 do 63 znaków")),
        "not-found" => (trf("Nie widzę sieci {0}", &[&net]), tr("Podejdź bliżej albo sprawdź router")),
        "no-address" => (trf("Sieć {0} nie dała adresu", &[&net]), tr("Router nie odpowiada na DHCP")),
        _ => (trf("Nie udało się połączyć z {0}", &[&net]), tr("Spróbuj jeszcze raz")),
    };
    s.toast(Art::Icon("wifiOff"), &title, sub, Toned::Danger);
    if why == "wrong-password" || why == "bad-password" {
        s.wifi_step = WifiStep::Pass;
        s.wifi_pass.clear();
        s.kb = Kb::default();
    } else if s.net {
        s.wifi_step = WifiStep::List;
        s.wifi_scan = true;
        s.networks.clear();
        s.net_asks.push(NetAsk::Scan);
    } else {
        s.wifi_step = WifiStep::List;
    }
}

/// What sold usb disk says: the computer took the card, let go of it (an
/// eject, or a desktop's "safely remove", which cuts the port) or left it
/// unclean (the cable pulled mid-copy), and once the card is checked and
/// mounted again it is read; or the card could not be shared.
fn disk(s: &mut State, news: crate::net::Disk) {
    use crate::net::Disk;
    match news {
        Disk::Ready => {}
        Disk::Attached => {
            // Nothing over the screen that could leave it while the computer has the card.
            s.sys_menu = None;
            super::event(s, "usb-in");
        }
        Disk::Ejected | Disk::Unplugged => s.disk_gone = Some("usb-eject"),
        Disk::Unclean => s.disk_gone = s.disk_gone.and(Some("usb-yank")),
        Disk::Back => {
            if let Some(event) = s.disk_gone.take() {
                super::event(s, event);
            }
        }
        Disk::Ended(Some(why)) => {
            eprintln!("solui: sold usb disk: {why}");
            if matches!(s.screen, Screen::GamesUsbWait | Screen::GamesUsb) {
                go(s, Screen::Games);
            }
            s.toast(Art::Icon("usb"), tr("Karta nie trafiła do komputera"), tr("Spróbuj jeszcze raz albo przez kartę SD"), Toned::Danger);
        }
        Disk::Ended(None) => {}
    }
}

/// What the console's Wi-Fi answered (net.rs), on the screen that asked.
pub fn heard(s: &mut State, heard: Heard) {
    match heard {
        Heard::Web(news) => web(s, news),
        Heard::Networks(nets) => {
            if s.screen != Screen::Wifi || s.wifi_step != WifiStep::List {
                return;
            }
            // None in reach yet: it looks again in a moment.
            s.wifi_scan = nets.is_empty();
            if s.wifi_scan {
                s.later.push((3.0, Later::Rescan));
            }
            s.networks = nets;
            // The network joined first, then the one kept, then the rest by their signal.
            let rank = |n: &model::Network| if is_joined(s, n) { 0 } else if n.saved { 1 } else { 2 };
            let mut ranked: Vec<_> = s.networks.iter().map(rank).zip(0..).collect();
            ranked.sort();
            s.networks = ranked.into_iter().map(|(_, i)| s.networks[i].clone()).collect();
            s.wifi_sel = s.wifi_sel.min(s.networks.len().saturating_sub(1));
        }
        Heard::Joined { net, ip } => {
            // Only the join this screen waits for ends it; one given up (B, the screen opened again,
            // another network chosen) still left the console on its network, which the status names.
            let waited = s.screen == Screen::Wifi
                && s.wifi_step == WifiStep::Join
                && s.networks.get(s.wifi_sel).is_some_and(|n| n.name == net);
            s.wifi_ip = Some(ip);
            // The clock from the network: files written from now on have their date.
            s.net_asks.push(NetAsk::Time);
            if waited {
                s.timer = None;
                joined_to(s, net);
            } else {
                s.net_asks.push(NetAsk::Status);
            }
        }
        // Only the join this screen waits for: one for another network is an earlier attempt's.
        Heard::Failed { net, why } => {
            let waited = s.screen == Screen::Wifi
                && s.wifi_step == WifiStep::Join
                && s.networks.get(s.wifi_sel).is_some_and(|n| n.name == net);
            if waited {
                failed(s, &why);
            }
        }
        Heard::Status(Status::Connected(net, ip)) => {
            // The clock from the network, once a link comes up.
            if s.wifi_ip.is_none() {
                s.net_asks.push(NetAsk::Time);
            }
            (s.wifi_net, s.wifi_ip) = (Some(net), Some(ip));
            s.status_tries = 0;
        }
        Heard::Status(Status::Off) => (s.wifi_net, s.wifi_ip) = (None, None),
        // Joining its network, at boot or after the link went: no link meanwhile, asked
        // again in a moment, for a minute at most (then with the half-minute check).
        Heard::Status(Status::Searching) => {
            s.wifi_ip = None;
            s.status_tries += 1;
            if s.status_tries < 20 {
                s.later.push((3.0, Later::Status));
            }
        }
        Heard::Synced { after_game, result, partial } => synced(s, after_game, result, partial),
        Heard::Covers(result) => covered(s, result),
        Heard::Games => {
            super::rescan(s);
            // The new games' achievement sets, for the game host to judge offline.
            if s.ra.is_some() && s.wifi_net.is_some() {
                s.net_asks.push(NetAsk::RaFetch);
            }
        }
        Heard::RaFetched(Ok((with, without))) => {
            eprintln!("solui: RetroAchievements sets: {with} games with one, {without} without");
            if std::mem::take(&mut s.ra_told) {
                s.toast(Art::Icon("trophy"), &trf("Zestawy osiągnięć gotowe: {0}", &[&with.to_string()]), tr("Działają też bez sieci"), Toned::Plain);
            }
            // A page waiting for its set has it now.
            if s.screen == Screen::Game {
                super::game::ask_set(s);
            }
        }
        Heard::RaFetched(Err(why)) => {
            eprintln!("solui: sold ra fetch: {why}");
            if std::mem::take(&mut s.ra_told) {
                s.toast(Art::Icon("wifiOff"), tr("Nie pobrano zestawów osiągnięć"), tr("Konsola spróbuje znowu po następnym odczycie karty"), Toned::Accent);
            }
        }
        Heard::Found(result) => super::matching::found(s, result),
        Heard::Resolved(result) => {
            // The saves as the card has them now.
            s.saves.clear();
            match result {
                Ok(kept_here) => {
                    let kept = if kept_here { tr("Zostaje zapis z tej konsoli") } else { tr("Zostaje zapis z chmury") };
                    s.toast(Art::Icon("cloud"), kept, tr("Drugi jest kopią w zapisach gry"), Toned::Plain);
                }
                Err(why) => {
                    eprintln!("solui: sold cloud resolve: {why}");
                    s.toast(Art::Icon("cloudOff"), tr("Nie rozstrzygnięto zapisów"), &why, Toned::Danger);
                }
            }
        }
        Heard::Timed(Ok(())) => {
            s.toast(Art::Icon("check"), tr("Czas zsynchronizowany"), tr("Zegar systemowy został zaktualizowany"), Toned::Plain);
        }
        Heard::Timed(Err(why)) => {
            if s.screen == Screen::Settings {
                s.toast(Art::Icon("warn"), tr("Nie udało się zsynchronizować czasu"), &why, Toned::Danger);
            }
        }
        // A TV that answers, found at start, comes on with the console.
        Heard::Cec(Some(on)) => {
            let found = on && !s.cec;
            s.cec = on;
            if found {
                super::tv(s, Cec::Wake { input: false });
            }
        }
        Heard::Cec(None) => {}
        Heard::Disk(news) => disk(s, news),
        Heard::Battery(battery) => super::charge(s, battery),
        Heard::RaLogin(Ok(account)) => ra_logged(s, Some(account)),
        Heard::RaSent(Ok((sent, left))) => {
            s.ra_queue = left;
            if sent > 0 {
                s.toast(Art::Icon("trophy"), &trf("Osiągnięcia wysłane: {0}", &[&sent.to_string()]), "RetroAchievements", Toned::Plain);
            }
        }
        // No network or a refused token: they wait, and how many is read again.
        Heard::RaSent(Err(why)) => {
            eprintln!("solui: sold ra send: {why}");
            s.net_asks.push(NetAsk::RaStatus);
        }
        Heard::RaStatus(account, waiting) => {
            s.ra = account;
            s.ra_queue = if s.ra.is_some() { waiting } else { 0 };
        }
        Heard::RaLogin(Err(why)) => {
            eprintln!("solui: sold ra login: {why}");
            // The password typed again; the name stays.
            if s.screen == Screen::RaLogin && s.ra_typing == RaTyping::Wait {
                s.ra_typing = RaTyping::Pass;
                s.kb = Kb::default();
            }
            let said = match &why[..] {
                "wrong-password" => tr("Zły login albo hasło"),
                "no-network" => tr("Brak połączenia z RetroAchievements"),
                other => other,
            };
            s.toast(Art::Icon("warn"), tr("Nie udało się zalogować"), said, Toned::Danger);
        }
        Heard::RaOut => ra_logged(s, None),
        Heard::RaSet { sys, title, set } => ra_set(s, sys, title, set),
        Heard::Broken(why) => {
            eprintln!("solui: sold: {why}");
            if s.screen == Screen::Wifi {
                s.timer = None;
                s.wifi_scan = false;
                s.wifi_step = WifiStep::List;
                s.toast(Art::Icon("wifiOff"), tr("Wi-Fi nie działa"), &why, Toned::Danger);
            }
        }
    }
}

/// Sends the saves to the cloud now (Wyślij teraz), when there is a
/// network to send them over.
pub fn sync(s: &mut State) {
    if s.wifi_net.is_none() {
        s.toast(Art::Icon("wifiOff"), tr("Najpierw Wi-Fi"), tr("Sieć ustawisz w Sieć i aktualizacje"), Toned::Accent);
        return;
    }
    s.wifi = true;
    s.net_asks.push(NetAsk::Sync { after_game: false });
    let cloud = s.cloud.clone().unwrap_or_default();
    s.toast(Art::Icon("cloudUp"), tr("Wysyłam zapisy"), &cloud, Toned::Plain);
}

/// Fetches the games' box art (Okładki i opisy), when there is a network
/// to fetch it over.
pub fn covers(s: &mut State) {
    if s.wifi_net.is_none() {
        s.toast(Art::Icon("wifiOff"), tr("Najpierw Wi-Fi"), tr("Sieć ustawisz w Sieć i aktualizacje"), Toned::Accent);
        return;
    }
    s.wifi = true;
    s.net_asks.push(NetAsk::Covers);
    let from = if s.cloud.is_some() { tr("Z Twojej chmury i libretro-thumbnails") } else { tr("Z libretro-thumbnails, po nazwach plików") };
    s.toast(Art::Icon("download"), tr("Pobieram okładki"), from, Toned::Plain);
}

/// The box art came: the card read again, so the games show it.
fn covered(s: &mut State, result: Result<(usize, usize), String>) {
    s.wifi = false;
    match result {
        Ok((got, missing)) => {
            super::rescan(s);
            let title = trf("Pobrano okładki: {0}", &[&got.to_string()]);
            let sub = if missing > 0 { trf("{0} bez okładki w libretro", &[&missing.to_string()]) } else { tr("Wszystkie gry mają okładki").into() };
            s.toast(Art::Icon("download"), &title, &sub, Toned::Plain);
        }
        Err(why) => {
            eprintln!("solui: sold covers: {why}");
            s.toast(Art::Icon("wifiOff"), tr("Nie pobrano okładek"), &why, Toned::Danger);
        }
    }
}

/// How a sync went: told when asked for, or after a game when anything
/// moved; a conflict waits on the game's page.
fn synced(s: &mut State, after_game: bool, result: Result<crate::net::Tally, String>, partial: Option<crate::net::Tally>) {
    s.wifi = false;
    match result {
        Ok(t) if t.conflicts > 0 => {
            s.synced = Some(trf("{0} w konflikcie", &[&t.conflicts.to_string()]));
            let sub = tr("Inna konsola ma inną wersję. Wybierzesz ją na stronie gry");
            s.toast(Art::Icon("cloud"), &trf("Zapisy w konflikcie: {0}", &[&t.conflicts.to_string()]), sub, Toned::Accent);
        }
        Ok(t) => {
            s.synced = Some(tr("Wszystko w chmurze").into());
            let moved = [(t.sent, tr("wysłane")), (t.fetched, "pobrane")];
            let said: Vec<String> = moved.iter().filter(|(n, _)| *n > 0).map(|(n, what)| format!("{n} {what}")).collect();
            if !after_game || !said.is_empty() {
                let sub = if said.is_empty() { tr("Nic nowego do wysłania").into() } else { said.join(", ") };
                s.toast(Art::Icon("cloud"), tr("Zapisy w chmurze"), &sub, Toned::Plain);
            }
        }
        Err(why) => {
            eprintln!("solui: sold cloud sync: {why}");
            // The saves that could be synced were: the conflicts it found wait on the games' pages all the same.
            s.synced = Some(match partial {
                Some(t) if t.conflicts > 0 => trf("{0} w konflikcie", &[&t.conflicts.to_string()]),
                _ => tr("Nie wysłano").into(),
            });
            s.toast(Art::Icon("cloudOff"), tr("Nie wysłano zapisów"), &why, Toned::Danger);
        }
    }
}

/// What the console's web panel says happened (sold web): its code, a
/// browser in, files coming and placed, the cloud linked from its page.
fn web(s: &mut State, news: Web) {
    // A browser at work is someone using the console: the idle time starts again, so the
    // console does not fall asleep, and stop the panel, in the middle of an upload.
    if !matches!(news, Web::Ready(..) | Web::Ended) {
        (s.idle, s.dimmed) = (0.0, false);
    }
    let net = s.wifi_net.clone().unwrap_or_default();
    let name = |sys: &str| model::SYSTEMS.iter().find(|x| x.id == sys).map_or("", |x| x.name);
    // A file is done: after the last of its batch, the panel is open again.
    let done = |s: &mut State| {
        if let Some(p) = s.panel.as_mut().filter(|p| p.state == PanelState::Upload) {
            p.p = 1.0;
            if p.done + 1 >= p.total {
                p.state = PanelState::Client;
            }
        }
    };
    let rescan = |s: &mut State| {
        super::rescan(s);
    };
    match news {
        Web::Ready(ip, code) => {
            if let Some(p) = s.panel.as_mut() {
                // The address itself in the QR: some phones do not ask the network for sol.local.
                let host = ip.clone().unwrap_or_else(|| "sol.local".into());
                p.qr = crate::net::qr(&format!("http://{host}/?kod={code}"), &code);
                p.code = code;
                p.ip = ip.unwrap_or_default();
            }
        }
        Web::Client(browser) => {
            if let Some(p) = s.panel.as_mut() {
                if p.state == PanelState::Wait {
                    p.state = PanelState::Client;
                }
                p.client.clone_from(&browser);
            }
            s.toast(Art::Icon("globe"), "WebUI otwarte", &format!("{browser}, w sieci {net}"), Toned::Plain);
        }
        Web::Upload(i, n, file) => {
            if let Some(p) = s.panel.as_mut() {
                *p = Panel { state: PanelState::Upload, p: 0.0, done: i.saturating_sub(1), total: n, file, ..p.clone() };
            }
        }
        Web::Progress(percent) => {
            if let Some(p) = s.panel.as_mut() {
                p.p = f64::from(percent) / 100.0;
            }
        }
        Web::Added(sys, file) => {
            rescan(s);
            s.net_asks.push(NetAsk::Games);
            let title = model::catalog().files.iter().find(|(_, _, path)| path.ends_with(&file)).map(|&(_, t, _)| t);
            let low = file.to_lowercase();
            let how = match () {
                () if crate::games::is_archive(&file) => "zawartości archiwum",
                () if [".iso", ".img", ".mdf", ".bin"].iter().any(|e| low.ends_with(e)) => "zawartości pliku",
                () => "rozszerzeniu pliku",
            };
            let sub = format!("{} · rozpoznano po {how}", name(&sys));
            s.toast(Art::Icon("upload"), &format!("Wgrano: {}", title.unwrap_or(&file)), &sub, Toned::Plain);
            done(s);
        }
        Web::Track(_) => done(s),
        Web::Unsorted(file) => {
            s.toast(Art::Icon("warn"), &trf("Nie rozpoznano: {0}", &[&file]), tr("Wybierz konsolę w przeglądarce"), Toned::Accent);
            done(s);
        }
        Web::Removed(sys, file) => {
            rescan(s);
            s.net_asks.push(NetAsk::Games);
            s.toast(Art::Icon("trash"), tr("Usunięto z konsoli"), &format!("{file} · {}", name(&sys)), Toned::Plain);
        }
        // Starred on the page: Galeria Sław, kept on the card as X keeps it.
        Web::Fav(on, sys, file) => {
            let stem = file.rsplit_once('.').map_or(&file[..], |(stem, _)| stem);
            let games = model::catalog().systems.iter().find(|(id, _)| *id == sys).map_or(&[][..], |&(_, games)| games);
            if let (Some(g), Some(sys)) = (games.iter().find(|g| g.name == stem), model::SYSTEMS.iter().find(|x| x.id == sys)) {
                let key = (sys.id, g.title);
                s.favs.retain(|f| *f != key);
                if on {
                    s.favs.push(key);
                }
                let title = if on { tr("Dodano do Galerii Sław") } else { tr("Usunięto z Galerii Sław") };
                s.toast(Art::Icon("star"), title, g.title, Toned::Plain);
            }
        }
        Web::Hidden => rescan(s),
        Web::Updated(version) => {
            if let Some(p) = s.panel.as_mut() {
                p.state = PanelState::Client;
            }
            // A handheld's U-Boot starts the new system with no trial (docs/ui.md).
            let how = if s.handheld { tr("Uruchamiam ponownie") } else { tr("Uruchamiam ponownie, na próbę") };
            s.toast(Art::Icon("restart"), &trf("Aktualizacja wgrana: {0}", &[&version]), how, Toned::Plain);
        }
        Web::Linked => {
            s.cloud = Some("Cloudflare".into());
            if s.screen == Screen::CloudLink {
                back_to_settings(s, tr("Zapisy i chmura"), 1);
            }
            s.toast(Art::Icon("cloud"), tr("Chmura połączona"), tr("Cloudflare · zapisy wyślą się po następnej grze"), Toned::Plain);
        }
        Web::Unlinked => {
            s.cloud = None;
            s.toast(Art::Icon("cloudOff"), tr("Chmura rozłączona"), tr("Zapisy zostają na karcie"), Toned::Plain);
        }
        Web::Ra(account) => ra_logged(s, account),
        Web::Set(key, value) => s.set_setting(&key, value),
        Web::Ended => {
            s.toast(Art::Icon("warn"), tr("WebUI przestało działać"), tr("Otwórz je jeszcze raz"), Toned::Danger);
        }
    }
}

/// Logs in to RetroAchievements with what was typed: sold on the console (the password on its input,
/// then forgotten), at once on the mockup's run.
fn ra_log_in(s: &mut State) {
    let user = s.ra_user.trim().to_owned();
    let pass = std::mem::take(&mut s.ra_pass);
    s.kb = Kb::default();
    if s.net {
        s.ra_typing = RaTyping::Wait;
        s.net_asks.push(NetAsk::RaLogin { user, pass });
    } else {
        ra_logged(s, Some((user, 1240)));
    }
}

/// Back on the game's page the login was opened from.
fn ra_back(s: &mut State) {
    s.ra_from_game = false;
    go(s, Screen::Game);
}

/// A game's set from sold, for its page: its texts made lasting once, then only what is unlocked changes.
fn ra_set(s: &mut State, sys: &'static str, title: &'static str, set: crate::net::RaSet) {
    use crate::net::RaSet;
    let open = s.game.is_some_and(|g| g.sys == sys && g.title == title);
    match set {
        RaSet::Cheevos(list) => {
            let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
            let known = s.ra_sets.get(&(sys, title)).filter(|old| old.len() == list.len());
            let fresh: Vec<_> = match known {
                Some(old) => old.iter().zip(&list).map(|(o, n)| (o.0, n.3)).collect(),
                None => list.into_iter().map(|(name, what, points, on)| ((leak(name), leak(what), points), on)).collect(),
            };
            s.ra_sets.insert((sys, title), fresh);
            if open {
                (s.ra_no_set, s.ra_unfetched) = (false, false);
            }
        }
        RaSet::None if open => (s.ra_no_set, s.ra_unfetched) = (true, false),
        RaSet::Unfetched if open => (s.ra_no_set, s.ra_unfetched) = (false, true),
        _ => {}
    }
}

/// Logged in to RetroAchievements (with the pad or on the web panel), or out.
fn ra_logged(s: &mut State, account: Option<(String, u32)>) {
    s.ra_typing = RaTyping::Off;
    (s.ra_user, s.ra_pass) = (String::new(), String::new());
    match account {
        Some((user, points)) => {
            s.ra = Some((user.clone(), points));
            // The card's games' sets, for the game host to judge offline; told when they are in.
            if s.net {
                s.net_asks.push(NetAsk::RaFetch);
                s.ra_told = true;
            }
            if s.screen == Screen::RaLogin {
                s.wifi = false;
                if s.ra_from_game {
                    ra_back(s);
                    super::game::ask_set(s);
                } else {
                    back_to_settings(s, "RetroAchievements", 0);
                }
            }
            let sub = trf("{0} · {1} pkt", &[&user, &points.to_string()]);
            s.toast(Art::Icon("trophy"), tr("Zalogowano do RetroAchievements"), &sub, Toned::Plain);
        }
        None => {
            s.ra = None;
            s.ra_queue = 0;
            // Another player's are not the page's to show.
            s.ra_sets.clear();
            s.toast(Art::Icon("trophy"), tr("Wylogowano z RetroAchievements"), "", Toned::Plain);
        }
    }
}

/// The events of these screens' side panel: a phone opening the web panel
/// or uploading through it, the cloud's address and token or the
/// RetroAchievements login typed in it. False when the screen does not take it.
pub fn event(s: &mut State, name: &str) -> bool {
    let panel_up = s.screen == Screen::Webpanel && s.wifi_net.is_some() && s.panel.is_some();
    match name {
        "panel-client" if panel_up => {
            if let Some(p) = s.panel.as_mut() {
                p.state = PanelState::Client;
            }
            let sub = format!("Safari · iPhone, w sieci {}", s.wifi_net.as_deref().unwrap_or(""));
            s.toast(Art::Icon("globe"), tr("WebUI otwarte"), &sub, Toned::Plain);
        }
        // Joining fails (the mockup's side panel): what the console's sold answers then.
        "wifi-wrong" if s.screen == Screen::Wifi && s.wifi_step == WifiStep::Join => failed(s, "wrong-password"),
        "wifi-gone" if s.screen == Screen::Wifi && s.wifi_step == WifiStep::Join => failed(s, "not-found"),
        "panel-update" if panel_up => web(s, Web::Updated("Sol 0.2".into())),
        "panel-upload" if panel_up => {
            if let Some(p) = s.panel.as_mut() {
                *p = Panel { state: PanelState::Upload, p: 0.0, done: 0, ..p.clone() };
            }
            s.later.push((0.16, model::Later::Upload));
        }
        "cloud-linked" if s.screen == Screen::CloudLink => {
            s.cloud = Some("Cloudflare".into());
            s.wifi = false;
            back_to_settings(s, tr("Zapisy i chmura"), 1);
            s.toast(Art::Icon("cloud"), tr("Chmura połączona"), tr("Cloudflare · zapisy wyślą się po następnej grze"), Toned::Plain);
        }
        "ra-logged" if s.screen == Screen::RaLogin => {
            s.ra = Some(("sol_gracz".into(), 1240));
            s.wifi = false;
            back_to_settings(s, "RetroAchievements", 0);
            s.toast(Art::Icon("trophy"), tr("Zalogowano do RetroAchievements"), "sol_gracz · 1240 pkt", Toned::Plain);
        }
        _ => return false,
    }
    true
}

/// The upload goes on by a tenth every 160 ms; each file done shows up as
/// a notification, and after the last the panel waits again.
pub fn upload_step(s: &mut State) {
    let Some(p) = s.panel.as_mut().filter(|p| p.state == PanelState::Upload) else {
        return;
    };
    p.p = (p.p + 0.1).min(1.0);
    if p.p >= 1.0 {
        let (_, title, sys) = PANEL_FILES[p.done];
        p.done += 1;
        p.p = 0.0;
        let last = p.done == PANEL_FILES.len();
        if last {
            p.state = PanelState::Client;
        }
        let by = if crate::games::disc_system(sys) { tr("numerze płyty") } else { "CRC" };
        let sub = format!("{} · rozpoznano po {by}", model::system_by_id(sys).name);
        s.toast(Art::Game(sys, title), &format!("Wgrano: {title}"), &sub, Toned::Plain);
        if last {
            return;
        }
    }
    s.later.push((0.16, model::Later::Upload));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network(name: &str) -> model::Network {
        model::Network { name: name.into(), bars: 3, open: false, saved: false }
    }

    fn joined_on(net: &str) -> Heard {
        Heard::Joined { net: net.into(), ip: "10.0.0.7".into() }
    }

    /// The join given up with B goes on in sold. Wi-Fi opened again meanwhile has no list until its scan
    /// answers, and a join that ends then looks no name up in it.
    #[test]
    fn a_late_join_on_a_reopened_wifi_screen_changes_nothing_there() {
        let mut s = State::daily();
        s.net = true;
        open_wifi(&mut s, Screen::Settings);
        assert!(s.networks.is_empty() && s.wifi_scan);
        s.net_asks.clear();
        heard(&mut s, joined_on("Dom"));
        assert_eq!((s.screen, s.wifi_step, s.wifi_scan), (Screen::Wifi, WifiStep::List, true));
        assert_eq!(s.wifi_net, None);
        assert_eq!(s.wifi_ip.as_deref(), Some("10.0.0.7"));
        assert_eq!(s.net_asks, [NetAsk::Time, NetAsk::Status]);
        assert!(s.toast.is_none());
    }

    /// Joining one network while the answer of an earlier join to another comes: that one is not recorded
    /// as the network joined, nor announced under the name of the one in focus.
    #[test]
    fn a_join_answer_for_another_network_does_not_end_this_join() {
        let mut s = State::daily();
        (s.net, s.screen, s.wifi_step, s.wifi_sel) = (true, Screen::Wifi, WifiStep::Join, 1);
        s.networks = vec![network("Dom"), network("Biuro")];
        s.timer = Some((60.0, 60.0, Then::Joined));
        heard(&mut s, joined_on("Dom"));
        assert_eq!((s.screen, s.wifi_step, s.wifi_net.clone()), (Screen::Wifi, WifiStep::Join, None));
        assert!(s.timer.is_some() && s.toast.is_none());
        assert!(s.net_asks.contains(&NetAsk::Status));
    }

    /// The join the screen waits for ends in the network it was started for, whatever the list says now.
    #[test]
    fn the_join_waited_for_ends_with_its_own_network() {
        let mut s = State::daily();
        (s.net, s.screen, s.wifi_step, s.wifi_sel, s.wifi_back) = (true, Screen::Wifi, WifiStep::Join, 1, Screen::Settings);
        s.networks = vec![network("Dom"), network("Biuro")];
        s.timer = Some((60.0, 60.0, Then::Joined));
        heard(&mut s, joined_on("Biuro"));
        assert_eq!((s.screen, s.wifi_net.as_deref(), s.timer), (Screen::Settings, Some("Biuro"), None));
        assert!(s.toast.as_ref().is_some_and(|t| t.title.contains("Biuro")));
    }

    /// A sync that failed on some saves is a failure, and what it did of the others is not lost: the
    /// conflicts it found are what the row says.
    #[test]
    fn a_partly_failed_sync_keeps_the_conflicts_it_found() {
        let mut s = State::daily();
        let failure = || Err("cloud: gba/X/save: boom".to_owned());
        heard(&mut s, Heard::Synced { after_game: false, result: failure(), partial: None });
        assert_eq!(s.synced.as_deref(), Some("Nie wysłano"));
        assert!(s.toast.as_ref().is_some_and(|t| t.tone == Toned::Danger && t.title == "Nie wysłano zapisów"));
        let partial = Some(crate::net::Tally { sent: 1, fetched: 0, conflicts: 2 });
        heard(&mut s, Heard::Synced { after_game: false, result: failure(), partial });
        assert_eq!(s.synced.as_deref(), Some("2 w konflikcie"));
        let nothing = Some(crate::net::Tally { sent: 3, fetched: 1, conflicts: 0 });
        heard(&mut s, Heard::Synced { after_game: false, result: failure(), partial: nothing });
        assert_eq!(s.synced.as_deref(), Some("Nie wysłano"));
    }

    /// B on a join gives it up in sold, which is stopped with no answer, so the next attempt is not ended by it.
    #[test]
    fn b_gives_up_the_join_in_sold() {
        let mut s = State::daily();
        (s.net, s.screen, s.wifi_step, s.wifi_sel) = (true, Screen::Wifi, WifiStep::Join, 0);
        s.networks = vec![network("Dom")];
        assert!(wifi_input(&mut s, Action::Back));
        assert_eq!((s.wifi_step, s.timer), (WifiStep::Pass, None));
        assert_eq!(s.net_asks, [NetAsk::GiveUpJoin, NetAsk::Status]);
    }

    /// The failure of an earlier attempt, on another network, does not end the one this screen waits for.
    #[test]
    fn a_late_failure_of_another_network_does_not_end_this_join() {
        let mut s = State::daily();
        (s.net, s.screen, s.wifi_step, s.wifi_sel) = (true, Screen::Wifi, WifiStep::Join, 1);
        s.networks = vec![network("Dom"), network("Biuro")];
        heard(&mut s, Heard::Failed { net: "Dom".into(), why: "wrong-password".into() });
        assert_eq!(s.wifi_step, WifiStep::Join);
        assert!(s.toast.is_none());
        heard(&mut s, Heard::Failed { net: "Biuro".into(), why: "wrong-password".into() });
        assert_eq!(s.wifi_step, WifiStep::Pass);
        assert!(s.toast.is_some());
    }

    /// The timer's end finds no network in focus on an emptied list: no join to end, no panic.
    #[test]
    fn the_joins_timer_with_no_list_does_not_index_it() {
        let mut s = State::daily();
        (s.net, s.screen, s.wifi_step, s.wifi_ip) = (false, Screen::Wifi, WifiStep::Join, None);
        s.networks.clear();
        joined(&mut s);
        assert_eq!(s.wifi_step, WifiStep::List);
        assert_eq!(s.wifi_net, None);
    }
}
