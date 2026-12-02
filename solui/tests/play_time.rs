//! Play time on the console's own run: the game host's `time` of every game
//! played, and its activity log (the profile's, /data/users/1/activity) by period; a line a power
//! cut left half written, or of a game no longer on the card, is skipped.
//! Its own process, as the card's games replace the mockup's.

use std::fs;
use std::path::Path;

use solui::model::{self, Period, State};
use solui::screens::App;

#[test]
fn play_time_comes_from_the_card() {
    let dir = std::env::temp_dir().join(format!("solui-play-time-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    for game in ["games/snes/Chrono Trigger (USA).sfc", "games/gb/Tetris (World).gb"] {
        fs::create_dir_all(dir.join(game).parent().unwrap()).unwrap();
        fs::write(dir.join(game), b"").unwrap();
    }
    let saves = dir.join("data/users/1/saves");
    for (game, secs) in [("snes/Chrono Trigger (USA)", "7200\n"), ("gb/Tetris (World)", "600\n")] {
        fs::create_dir_all(saves.join(game)).unwrap();
        fs::write(saves.join(game).join("time"), secs).unwrap();
    }
    let now = model::now();
    let log = format!(
        "{}\t3000\tsnes\tChrono Trigger (USA)\n0\t1200\tsnes\tChrono Trigger (USA)\n{}\t600\tgb\tTetris (World)\n\
         {}\t900\tnes\tGone (USA)\n{}\t40",
        now - 3600,
        now - 40 * 86_400,
        now - 7200,
        now - 60,
    );
    fs::write(dir.join("data/users/1/activity"), log).unwrap();
    let mut app = App::new(Path::new("/nonexistent"), State::daily());
    app.use_console(&dir.join("data"));
    app.use_games(&dir.join("games"));
    app.use_profile_saves();

    let all: Vec<(&str, u64)> = model::time_in(Period::All).iter().map(|p| (p.1, p.2)).collect();
    assert_eq!(all, [("Chrono Trigger", 7200), ("Tetris", 600)], "the totals, also of play before the log");
    let week: Vec<(&str, u64)> = model::time_in(Period::Week).iter().map(|p| (p.1, p.2)).collect();
    assert_eq!(week, [("Chrono Trigger", 3000)], "dated sessions only, of games on the card");
    assert_eq!(model::time_in(Period::Year).len(), 2);
    assert_eq!(model::days_since("snes", "Chrono Trigger"), Some(0));
    assert_eq!(model::time_of("gb", "Tetris"), Some(600));

    // Kronika gracza: the card's games have no box art yet, so each drawn cover says its time
    // where its console's name would be.
    let s = &mut app.state;
    s.history = true;
    s.lib_sys = model::entries_of(true).iter().position(|e| e.id == "time").unwrap();
    (s.screen, s.lib_games) = (model::Screen::Library, true);
    app.input(solui::input::Action::Right);
    let dump = app.dump();
    assert!(dump.contains("\"2 h\"") && dump.contains("\"10 min\""), "the times on the drawn covers");
    let _ = fs::remove_dir_all(&dir);
}
