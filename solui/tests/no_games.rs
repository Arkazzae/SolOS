//! The console's own run on a card with no game it takes: the scan says so
//! and leads back to the ways of adding games, not to an empty Start; and
//! the first run's "later" counts the card, which may have games from the
//! WebUI by then. Its own process, as the card's games replace the mockup's.

use std::fs;
use std::path::Path;

use solui::input::Action::*;
use solui::model::{Screen, State};
use solui::screens::App;

#[test]
fn no_games_found_leads_back_to_adding_them() {
    let dir = std::env::temp_dir().join(format!("solui-no-games-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    // A file in no console's folder, and one no console takes.
    fs::create_dir_all(dir.join("games/snes")).unwrap();
    fs::create_dir_all(dir.join("data")).unwrap();
    fs::write(dir.join("games/Tetris (World).gb"), b"").unwrap();
    fs::write(dir.join("games/snes/notes.txt"), b"").unwrap();
    let mut app = App::new(Path::new("/nonexistent"), State::daily());
    app.use_console(&dir.join("data"));
    app.use_games(&dir.join("games"));
    assert_eq!(solui::model::total(), 0);

    let s = &mut app.state;
    (s.usb_disk, s.setup_done, s.screen) = (false, true, Screen::GamesDone);
    app.input(Accept);
    assert_eq!(app.state.screen, Screen::Games, "back to the ways of adding games");

    // The first run's "later" with none: Start says how to add them.
    let s = &mut app.state;
    (s.setup_done, s.screen, s.focus) = (false, Screen::Games, 2);
    app.input(Accept);
    assert_eq!((app.state.screen, app.state.setup_done, app.state.empty), (Screen::Home, true, true));

    // A game came through the WebUI meanwhile: "later" shows it on Start.
    fs::write(dir.join("games/snes/Chrono Trigger (USA).sfc"), b"").unwrap();
    assert!(solui::games::rescan());
    let s = &mut app.state;
    (s.setup_done, s.screen, s.focus) = (false, Screen::Games, 2);
    app.input(Accept);
    assert_eq!((app.state.screen, app.state.empty), (Screen::Home, false));
    let _ = fs::remove_dir_all(&dir);
}
