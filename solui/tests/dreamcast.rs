//! Own process since opening the card replaces the mockup's catalog.

use std::fs;
use std::path::Path;

use solui::input::Action::*;
use solui::model::{self, GameMenu, HostCmd, SaveKind, Screen, Start, State};
use solui::screens::App;

#[test]
fn dreamcast_resumes_chds_with_a_per_game_vmu_and_manual_states() {
    let dir = std::env::temp_dir().join(format!("solui-dc-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let games = dir.join("games");
    let saves = dir.join("data/users/1/saves/dc/Taxi");
    fs::create_dir_all(games.join("dreamcast")).unwrap();
    fs::create_dir_all(&saves).unwrap();
    for file in ["Taxi.CHD", "Tennis.chd", "Other.gdi", "Archive.zip", "Disc.iso"] {
        fs::write(games.join("dreamcast").join(file), b"").unwrap();
    }
    fs::write(saves.join("sram"), vec![0; 131072]).unwrap();
    fs::write(saves.join("time"), "900\n").unwrap();
    fs::write(saves.join("qr.ppm"), "P6\n# played 900\n640 480\n255\n").unwrap();
    for file in ["qr", "state-3"] {
        fs::write(saves.join(file), b"snapshot").unwrap();
    }

    let mut app = App::new(Path::new("/nonexistent"), State::daily());
    app.use_console(&dir.join("data"));
    app.use_games(&games);
    app.use_profile_saves();
    app.use_host(Some(vec!["dc".to_owned()]));
    assert_eq!(model::games_of("dc").len(), 2);
    let recent = &model::recent()[0];
    assert_eq!((recent.sys, recent.title), ("dc", "Taxi"));
    assert!(recent.qr && recent.frame.unwrap().1 == (640, 480));
    let list = app.state.saves("dc", "Taxi");
    assert_eq!(list.iter().map(|s| s.kind).collect::<Vec<_>>(), [SaveKind::Qr, SaveKind::Sram, SaveKind::State(3)]);
    assert!(list[1].card);
    assert_eq!(list[1].size, "128 KB");
    assert!(app.state.saves("dc", "Tennis").is_empty());

    app.input(NextTab);
    let at = model::entries_of(true).iter().position(|e| e.id == "dc").unwrap();
    app.state.lib_sys = at - 1;
    app.input(Right);
    assert!(app.dump().contains("Obsługa Dreamcasta jest eksperymentalna"));
    app.input(Accept);
    app.input(Menu);
    assert_eq!(app.state.screen, Screen::Game);
    app.input(NextTab);
    assert!(app.dump().contains("Karta VMU"));
    app.input(Accept);
    app.step(2.0);
    let game = app.take_play().unwrap();
    assert_eq!((game.sys, &game.file), ("dc", &games.join("dreamcast/Taxi.CHD")));
    assert_eq!(game.start, Start::Resume);
    assert!(game.quick_resume && game.states);

    app.menu(&game, GameMenu { frame: dir.join("frame.ppm"), size: (640, 480), dir: saves, played: 905, discs: None });
    app.input(Down);
    app.input(Accept);
    assert_eq!(app.take_host(), Some(HostCmd::Save));
    app.input(Down);
    app.input(Accept);
    app.input(Accept);
    assert_eq!(app.take_host(), Some(HostCmd::Load(3)));
    fs::remove_dir_all(dir).unwrap();
}
