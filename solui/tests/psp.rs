//! A PSP disc from the library to the game host, with play time but no snapshots.
//! Its own process since opening the card replaces the mockup's games.

use std::fs;
use std::path::Path;

use solui::input::Action::*;
use solui::model::{self, GameMenu, HostCmd, Screen, Start, State};
use solui::screens::App;

#[test]
fn psp_launches_the_iso_and_keeps_saves_in_the_game() {
    let dir = std::env::temp_dir().join(format!("solui-psp-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let games = dir.join("games/psp");
    let saves = dir.join("data/users/1/saves/psp/Patapon (USA)");
    fs::create_dir_all(&games).unwrap();
    fs::create_dir_all(&saves).unwrap();
    for file in ["Patapon (USA).ISO", "Archive.zip", "Compressed.cso", "EBOOT.PBP", "Track.bin", "MEMORY-stick.iso", "console-key.ISO"] {
        fs::write(games.join(file), b"").unwrap();
    }
    // Old host versions could leave empty snapshots and a screenshot behind.
    fs::write(saves.join("time"), "900\n").unwrap();
    fs::write(saves.join("qr.ppm"), "P6\n# played 900\n480 272\n255\n").unwrap();
    for file in ["qr", "state-1"] {
        fs::write(saves.join(file), b"").unwrap();
    }

    let mut app = App::new(Path::new("/nonexistent"), State::daily());
    app.use_console(&dir.join("data"));
    app.use_games(&dir.join("games"));
    app.use_profile_saves();
    app.use_host(Some(vec!["psp".to_owned()]));
    assert_eq!(model::total(), 1);
    let recent = &model::recent()[0];
    assert_eq!((recent.sys, recent.title, recent.play), ("psp", "Patapon", "15 min"));
    assert!(!recent.qr && recent.frame.is_none());
    assert!(app.state.saves("psp", "Patapon").is_empty());

    app.input(NextTab);
    let psp = model::entries_of(true).iter().position(|e| e.id == "psp").unwrap();
    app.state.lib_sys = psp - 1;
    app.input(Right);
    assert!(app.dump().contains("Obsługa PSP jest eksperymentalna"));
    app.input(Accept);
    app.input(Menu);
    assert_eq!(app.state.screen, Screen::Game);
    app.input(NextTab);
    assert!(app.dump().contains("Memory Stick"));
    app.input(Back);
    app.input(Accept);
    assert_eq!(app.state.screen, Screen::Launch);
    app.step(2.0);
    let game = app.take_play().unwrap();
    assert_eq!((game.sys, &game.file), ("psp", &games.join("Patapon (USA).ISO")));
    assert_eq!(game.start, Start::Fresh);
    assert!(!game.quick_resume && !game.states);

    app.menu(&game, GameMenu { frame: dir.join("frame.ppm"), size: (480, 272), dir: saves, played: 905, discs: None });
    for _ in 0..2 {
        app.input(Down);
        assert!(app.dump().contains("PSP nie obsługuje stanów gry."));
        app.input(Accept);
        assert!(!app.state.ig.load && app.take_host().is_none());
    }
    for _ in 0..7 {
        app.input(Down);
    }
    assert!(app.dump().contains("Przed wyjściem zapisz grę w jej menu."));
    app.input(Accept);
    assert_eq!(app.take_host(), Some(HostCmd::Quit));
    app.played(&game, true);
    assert_eq!(app.state.toast.as_ref().unwrap().title, "Gra zakończona");
    fs::remove_dir_all(&dir).unwrap();
}
