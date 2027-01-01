//! One process for the card, since opening it replaces the mockup's catalog.

use std::fs;
use std::path::Path;

use solui::input::Action::*;
use solui::model::{self, GameMenu, HostCmd, SaveKind, Screen, Start, State};
use solui::screens::App;

#[test]
fn gamecube_discs_keep_individual_states_beside_one_profile_card() {
    let dir = std::env::temp_dir().join(format!("solui-gamecube-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let games = dir.join("games");
    let saves = dir.join("data/users/1/saves/gamecube");
    let disc = saves.join("Party (USA)");
    fs::create_dir_all(&disc).unwrap();
    fs::create_dir_all(games.join("gamecube/media")).unwrap();
    fs::create_dir_all(games.join("GC")).unwrap();
    fs::create_dir_all(games.join("ngc")).unwrap();
    for file in ["gamecube/Party (USA).RVZ", "GC/Tennis.GCM", "ngc/Zoo.iso", "GC/Copy.zip", "GC/Card-A.RAW.iso", "ngc/Track.bin"] {
        fs::write(games.join(file), b"").unwrap();
    }
    fs::write(games.join("gamecube/media/games.tsv"), "file\tname\tplayers\nParty (USA).RVZ\tMario Party 4 (USA)\t4\n").unwrap();
    fs::write(saves.join("card-a.raw"), b"shared").unwrap();
    fs::write(disc.join("time"), "900\n").unwrap();
    fs::write(disc.join("qr.ppm"), "P6\n# played 900\n640 480\n255\n").unwrap();
    for file in ["qr", "state-2"] {
        fs::write(disc.join(file), b"snapshot").unwrap();
    }

    let mut app = App::new(Path::new("/nonexistent"), State::daily());
    app.use_console(&dir.join("data"));
    app.use_games(&games);
    app.use_profile_saves();
    app.use_host(Some(vec!["gamecube".to_owned()]));
    assert_eq!(model::games_of("gamecube").len(), 3);
    let recent = &model::recent()[0];
    assert_eq!((recent.sys, recent.title, recent.play), ("gamecube", "Mario Party 4", "15 min"));
    assert!(recent.qr && recent.frame.unwrap().1 == (640, 480));
    let snapshots = app.state.saves("gamecube", "Mario Party 4");
    assert_eq!(snapshots.iter().map(|save| save.kind).collect::<Vec<_>>(), [SaveKind::Qr, SaveKind::State(2)]);
    assert!(app.state.saves("gamecube", "Tennis").is_empty());
    for handheld in [false, true] {
        assert_eq!(model::slow_game(handheld, "gamecube", "Tennis"), Some("Może zwalniać na tej konsoli"));
    }

    app.input(NextTab);
    let gc = model::entries_of(true).iter().position(|e| e.id == "gamecube").unwrap();
    app.state.lib_sys = gc - 1;
    app.input(Right);
    assert!(app.dump().contains("Obsługa GameCube jest eksperymentalna"));
    app.input(Accept);
    app.input(Menu);
    assert_eq!(app.state.screen, Screen::Game);
    assert!(app.dump().contains("Redump, po numerze płyty"));
    app.input(NextTab);
    assert!(app.dump().contains("Wspólna karta pamięci GameCube"));
    app.input(Accept);
    app.step(2.0);
    let game = app.take_play().unwrap();
    assert_eq!((game.sys, &game.file), ("gamecube", &games.join("gamecube/Party (USA).RVZ")));
    assert_eq!((game.start, game.players), (Start::Resume, 4));
    assert!(game.quick_resume && game.states);

    app.menu(&game, GameMenu { frame: dir.join("frame.ppm"), size: (640, 480), dir: disc, played: 905, discs: None });
    app.input(Down);
    app.input(Accept);
    assert_eq!(app.take_host(), Some(HostCmd::Save));
    app.input(Down);
    app.input(Accept);
    app.input(Accept);
    assert_eq!(app.take_host(), Some(HostCmd::Load(2)));
    assert_eq!(fs::read(saves.join("card-a.raw")).unwrap(), b"shared");

    // The handheld's compact library still shows both warnings in English.
    let handheld = solui::device::Device::of_board("tsp", true);
    solui::ui::set_view(handheld.view());
    let mut app = App::new(Path::new("/nonexistent"), State::daily());
    app.use_device(&handheld);
    app.state.set_setting("system.lang", 1);
    app.input(NextTab);
    let gc = model::entries_of(app.state.history).iter().position(|e| e.id == "gamecube").unwrap();
    app.state.lib_sys = gc - 1;
    app.input(Right);
    assert!(app.dump().contains("GameCube support is experimental"));
    app.input(Accept);
    assert!(app.dump().contains("May slow down on this console"));
    fs::remove_dir_all(&dir).unwrap();
}
