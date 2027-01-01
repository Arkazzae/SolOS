//! One process for the card, since opening it replaces the mockup's catalog.

use std::fs;
use std::path::Path;

use solui::input::Action::*;
use solui::model::{self, SaveKind, Screen, Start, State};
use solui::screens::App;

#[test]
fn nds_launches_an_unpacked_card_with_its_stacked_preview_and_saves() {
    let dir = std::env::temp_dir().join(format!("solui-nds-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let cards = dir.join("games/nds");
    let saves = dir.join("data/users/1/saves/nds/Demo (World)");
    fs::create_dir_all(cards.join("media/boxart")).unwrap();
    fs::create_dir_all(&saves).unwrap();
    for file in ["Demo (World).NDS", "Zebra.srl", "Copy.zip", "Game.7z", "Backup.rar", "Other.sav", "Demo.dsi"] {
        fs::write(cards.join(file), b"").unwrap();
    }
    fs::write(cards.join("media/games.tsv"), "file\tname\nDemo (World).NDS\tDrawing (World)\n").unwrap();
    fs::write(cards.join("media/boxart/Demo (World).webp"), b"").unwrap();
    fs::write(saves.join("time"), "900\n").unwrap();
    fs::write(saves.join("qr.ppm"), "P6\n# played 900\n256 384\n255\n").unwrap();
    for file in ["sram", "qr", "state-2"] {
        fs::write(saves.join(file), b"save").unwrap();
    }

    let mut app = App::new(Path::new("/nonexistent"), State::daily());
    app.use_console(&dir.join("data"));
    app.use_games(&dir.join("games"));
    app.use_profile_saves();
    app.use_host(Some(vec!["nds".to_owned()]));
    assert_eq!(model::games_of("nds").len(), 2);
    assert!(model::game("nds", "Zebra").is_some());
    assert!(model::game("nds", "Drawing").unwrap().img.ends_with("media/boxart/Demo (World).webp"));
    let ds = model::system_by_id("nds");
    assert!(ds.partial);
    assert_eq!(ds.res, (256, 384));
    let recent = &model::recent()[0];
    assert_eq!((recent.sys, recent.title, recent.play), ("nds", "Drawing", "15 min"));
    assert!(recent.qr && recent.frame.unwrap().1 == ds.res);
    let saves = app.state.saves("nds", "Drawing");
    assert_eq!(saves.iter().map(|save| save.kind).collect::<Vec<_>>(), [SaveKind::Qr, SaveKind::Sram, SaveKind::State(2)]);

    app.input(NextTab);
    let index = model::entries_of(true).iter().position(|e| e.id == "nds").unwrap();
    app.state.lib_sys = index - 1;
    app.input(Right);
    assert!(app.dump().contains("Poruszaj rysikiem"));
    app.input(Accept);
    app.input(Menu);
    assert_eq!(app.state.screen, Screen::Game);
    assert!(app.dump().contains("No-Intro, po kodzie gry lub nazwie"));
    app.input(Back);
    app.input(Accept);
    app.step(2.0);
    let game = app.take_play().unwrap();
    assert_eq!((game.sys, &game.file), ("nds", &cards.join("Demo (World).NDS")));
    assert_eq!(game.start, Start::Resume);
    assert!(game.quick_resume && game.states);
    fs::remove_dir_all(&dir).unwrap();
}
