//! The handheld's real App path with simulated hardware: timers must work with no next press,
//! notifications wait behind the OSD, and the first run never asks to pair its own buttons.

use std::path::Path;

use solui::device::Device;
use solui::handheld::Lights;
use solui::input::Action::*;
use solui::model::{Art, OSD_SHOWN, Screen, State, TOAST_CLOSING, Tone};
use solui::screens::App;

fn handheld(state: State) -> App {
    solui::ui::set_view(Device::of_board("tsp", true).view());
    let mut app = App::new(Path::new("/nonexistent"), state);
    app.use_device(&Device::of_board("tsp", true));
    app
}

#[test]
fn unattended_timers_drive_the_hardware_and_preserve_notifications() {
    let mut app = handheld(State::daily());
    app.passed(0.0);
    app.state.toast(Art::Icon("bolt"), "Ładowanie", "76 %", Tone::Plain);
    app.input(VolumeUp);
    assert_eq!(app.hardware_of().unwrap().simulated().unwrap().volume, 9);
    // At :59 the status clock also requests a wake in one second. Advance
    // the simulated OSD until its deadline is earlier than any clock tick.
    let elapsed = 0.25;
    app.passed(elapsed);
    let until_close = OSD_SHOWN - TOAST_CLOSING - elapsed;
    assert!((app.wake_in().unwrap() - until_close).abs() < 0.001);
    assert!(app.passed(until_close + 0.01), "starts closing without another button");
    assert_eq!(app.state.toast_clock, 0.0, "the notification waits for the OSD");
    assert!(app.passed(TOAST_CLOSING), "removes the OSD without another button");
    assert!(app.state.osd.is_none());
    assert!(app.state.toast.is_some());
    assert_eq!(app.state.toast_clock, 0.0);
    app.passed(0.2);
    assert!((app.state.toast_clock - 0.2).abs() < 0.001);

    app.state.toast = None;
    app.state.toasts.clear();
    app.hardware_of().unwrap().simulated().unwrap().battery.percent = 14;
    let mut waited = 0.0;
    while app.state.cell.unwrap().percent != 14 && waited < 30.0 {
        let until = app.wake_in().unwrap();
        assert!(until > 0.0 && until <= 30.0, "battery polling wakes an idle App");
        app.passed(until);
        waited += until;
    }
    assert_eq!(app.state.cell.unwrap().percent, 14);

    app.state.toast = None;
    app.state.toasts.clear();
    app.state.idle = 0.0;
    app.passed(59.0);
    assert!(!app.state.dimmed);
    assert!((app.wake_in().unwrap() - 1.0).abs() < 0.001);
    app.passed(1.0);
    assert!(app.state.dimmed);
    assert_eq!(app.hardware_of().unwrap().simulated().unwrap().brightness, 1);
    app.input(Right);
    assert!(!app.state.dimmed);
    assert_eq!(app.hardware_of().unwrap().simulated().unwrap().brightness, 6);

    app.input(Power);
    app.passed(0.0);
    assert_eq!(app.state.screen, Screen::Asleep);
    let hw = app.hardware_of().unwrap().simulated().unwrap();
    assert!(!hw.screen_on);
    assert_eq!(hw.lights, Lights::OFF);
    drop(hw);
    app.input(Power);
    assert_eq!(app.state.screen, Screen::Home);
    assert!(app.hardware_of().unwrap().simulated().unwrap().screen_on);
    assert!(!app.state.net_asks.iter().any(|a| matches!(a, solui::model::NetAsk::Cec(_))));
}

#[test]
fn first_run_and_settings_belong_to_the_handheld() {
    let mut app = handheld(State::fresh());
    solui::screens::go(&mut app.state, Screen::Boot);
    for _ in 0..300 {
        app.step(1.0 / 60.0);
    }
    assert_eq!(app.state.screen, Screen::Lang);
    app.input(Accept);
    assert_eq!(app.state.screen, Screen::Sleep, "no TV edge calibration");
    app.input(Back);
    assert_eq!(app.state.screen, Screen::Lang);
    app.input(Accept);
    app.input(Accept);
    assert_eq!(app.state.screen, Screen::Games);
    let rows: Vec<_> = solui::model::settings(&app.state).iter().flat_map(|c| c.opts.iter().map(|o| o.id)).collect();
    for id in ["video.brightness", "sound.volume", "lights.color", "pad.rumble"] {
        assert!(rows.contains(&id));
    }
    for id in ["video.edges", "video.resolution", "tv.sleep", "tv.wake"] {
        assert!(!rows.contains(&id));
    }
    let text = "sound.volume=65\nvideo.brightness=80\nlights.color=white\npad.rumble=off\n";
    solui::store::parse(text, &mut app.state);
    let saved = solui::store::serialize(&app.state);
    for line in text.lines() {
        assert!(saved.lines().any(|s| s == line), "keeps {line}");
    }
    assert!(!saved.contains("video.edges="));
    app.event("cold-no-pad");
    for _ in 0..300 {
        app.step(1.0 / 60.0);
    }
    assert_eq!(app.state.screen, Screen::Lang, "its own buttons need no reconnection");
    assert!(!app.event("pad-off"));
    assert!(app.state.pad_on);
}

fn focus_box(app: &App, class: &str) -> (f32, f32, f32, f32) {
    let dump = app.dump();
    let row = dump.lines().rev().find(|l| {
        let classes = l.split("\"cls\": \"").nth(1).and_then(|v| v.split('"').next()).unwrap_or("");
        class.split_whitespace().all(|want| classes.split_whitespace().any(|got| got == want))
    }).unwrap_or_else(|| panic!("missing {class} on {:?}", app.state.screen));
    let number = |key| row.split(&format!("\"{key}\": ")).nth(1).unwrap().split(',').next().unwrap().parse().unwrap();
    (number("x"), number("y"), number("w"), number("h"))
}

#[test]
fn focus_never_leaves_the_handheld_view() {
    let mut app = handheld(State::daily());
    app.input(NextTab);
    app.input(Accept);
    for action in [Right, Right, Down, Right, Down, Down, Down, Down, Down, Down, Down] {
        app.input(action);
        for _ in 0..600 {
            if !app.step(1.0 / 60.0) { break; }
        }
        let (x, y, w, h) = focus_box(&app, "gt is-focus");
        assert!(x >= 0.0 && x + w <= 1600.0, "all columns fit: {x} + {w}");
        assert!(y >= solui::ui::TOP && y + h <= 900.0 - solui::ui::BOTTOM, "focused cover fits: {y} + {h}");
    }
    app.state.screen = Screen::Settings;
    app.state.set_idx = 7;
    app.state.in_page = true;
    app.state.set_opt = 0;
    for _ in 0..8 {
        app.input(Down);
        let (_, y, _, h) = focus_box(&app, "set-row is-focus");
        assert!(y >= solui::ui::TOP && y + h <= 900.0 - solui::ui::BOTTOM, "focused setting fits: {y} + {h}");
    }
    app.state.set_idx = 2;
    app.state.set_opt = 0;
    app.input(Accept);
    assert_eq!(app.state.screen, Screen::Pair, "the simulator opens pairing for an extra pad too");
    app.input(Back);
    assert_eq!(app.state.screen, Screen::Settings);

    app.state.set("play.sys", "snes");
    app.state.set("play.title", "Super Mario World");
    app.state.screen = Screen::InGame;
    for _ in 0..7 {
        app.input(Down);
        let (_, y, _, h) = focus_box(&app, "ig-row is-focus");
        assert!(y >= solui::ui::TOP && y + h <= 900.0 - solui::ui::BOTTOM, "game menu's focused row fits: {y} + {h}");
    }
}

#[test]
fn the_power_menu_controls_the_existing_game_host() {
    use solui::model::{HostCmd, Modal};
    let mut app = handheld(State::daily());
    app.use_host(None);
    app.state.set("play.sys", "snes");
    app.state.set("play.title", "Super Mario World");
    app.state.screen = Screen::InGame;
    app.input(PowerHold);
    for _ in 0..7 {
        let (_, y, _, h) = focus_box(&app, "ig-row is-focus");
        assert!(y >= solui::ui::TOP && y + h <= 900.0 - solui::ui::BOTTOM, "system row fits: {y} + {h}");
        app.input(Down);
    }
    app.input(Back);
    assert_eq!(app.take_host(), Some(HostCmd::Resume));
    assert_eq!(app.state.screen, Screen::Play);
    assert!(app.take_play().is_none(), "the game already runs");

    app.state.screen = Screen::InGame;
    app.input(PowerHold);
    app.input(Accept);
    assert_eq!(app.take_host(), Some(HostCmd::Resume));
    assert!(app.take_play().is_none());

    app.state.screen = Screen::InGame;
    app.input(PowerHold);
    for _ in 0..3 { app.input(Down); }
    app.input(Accept);
    assert_eq!(app.state.modal, Some(Modal::Players));
    assert_eq!(app.state.screen, Screen::InGame);
    app.input(Back);
    assert!(app.take_host().is_none(), "seating does not resume the host behind the modal");

    app.input(PowerHold);
    app.input(Down);
    app.input(Accept);
    assert_eq!(app.take_host(), Some(HostCmd::Quit));
    assert!(app.state.left_game);
}

#[test]
fn an_empty_battery_powers_the_handheld_off_unless_it_charges() {
    use solui::handheld::{Battery, EMPTY};
    let mut app = handheld(State::daily());
    app.passed(0.0);
    app.hardware_of().unwrap().simulated().unwrap().battery = Battery { percent: EMPTY, charging: true };
    app.passed(30.0);
    assert_eq!(app.state.cell, Some(Battery { percent: EMPTY, charging: true }));
    assert_eq!(app.state.screen, Screen::Home, "charging, it plays on");

    app.hardware_of().unwrap().simulated().unwrap().battery = Battery { percent: EMPTY, charging: false };
    app.state.sys_menu = Some(0);
    app.passed(30.0);
    assert_eq!(app.state.screen, Screen::PowerOff, "empty, it powers off");
    assert_eq!(app.state.sys_menu, None);
    assert!(app.dump().contains("Bateria jest pusta"), "and says why");
    assert!(app.state.toast.is_none() && app.state.toasts.is_empty(), "alone");

    // The simulator's low battery, pressed again, is an empty one; the game's host leaves on it.
    let mut app = handheld(State::daily());
    app.event("low-battery");
    assert_eq!(app.state.cell.unwrap().percent, 12);
    app.passed(0.0);
    assert_eq!(app.state.screen, Screen::Home);
    app.event("low-battery");
    app.passed(0.0);
    assert_eq!(app.state.screen, Screen::PowerOff);

    let data = std::env::temp_dir().join(format!("solui-empty-{}", std::process::id()));
    std::fs::create_dir_all(&data).unwrap();
    let hw = solui::handheld::Hardware::sim();
    hw.simulated().unwrap().battery = Battery { percent: EMPTY + 1, charging: false };
    let mut host = solui::handheld_run::Session::with_hardware(hw, &data, "nes");
    assert!(!host.empty());
    host.hardware().simulated().unwrap().battery.percent = EMPTY;
    host.tick(30.0);
    assert!(host.empty(), "read every half a minute in a game too");
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn the_buttons_row_shows_with_a_bluetooth_pad_only() {
    let page = |pad: bool| {
        let mut app = handheld(State::daily());
        if pad {
            app.state.seats[1] = Some(solui::model::Seat { id: "aa:bb".into(), label: "Xbox Wireless Controller".into() });
        }
        app.state.screen = Screen::Settings;
        app.state.set_idx = solui::model::settings(&app.state).iter().position(|c| c.name == "Pady i gracze").unwrap();
        (app.state.in_page, app.state.set_opt) = (true, 0);
        app.input(Down);
        app.dump()
    };
    assert!(!page(false).contains("Przyciski w grach"), "the built-in buttons are the same in either");
    assert!(page(true).contains("Przyciski w grach"), "a Bluetooth pad's change");
}

#[test]
fn only_the_zero_2_w_marks_games_slow() {
    use solui::model::slow_game;
    assert!(slow_game(true, "n64", "GoldenEye 007").is_none(), "the handheld has twice its speed");
    assert!(slow_game(true, "n64", "Super Mario 64").is_none());
    assert!(slow_game(false, "n64", "GoldenEye 007").is_some(), "the TV's Zero 2 W: its heavy N64 games");
    assert!(slow_game(false, "ps1", "Crash Bandicoot").is_none());
    let mut app = handheld(State::daily());
    app.input(NextTab);
    let n64 = solui::model::entries_of(app.state.history).iter().position(|e| e.id == "n64").unwrap();
    app.state.lib_sys = n64 - 1;
    app.input(Right);
    assert!(!app.dump().contains("uciągnie tylko część"), "not the Zero 2 W's reason");
}
