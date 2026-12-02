//! The favourites (the profile's, /data/users/1/favourites) outlive a scan that does not see their games: a game hidden in
//! the web panel, or a games partition that is not there to read, takes no star from the file, and
//! the star is back with the game. Its own process, as the card's games replace the mockup's.

use std::fs;
use std::path::Path;

use solui::model::{Screen, State};
use solui::store::Store;

fn put(dir: &Path, path: &str, bytes: &[u8]) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn rescan(s: &mut State) {
    solui::screens::go(s, Screen::GamesScan);
}

/// A game of the card by its console and file name: how the state names it.
fn on_card(sys: &str, name: &str) -> (&'static str, &'static str) {
    let catalog = solui::model::catalog();
    let (id, games) = catalog.systems.iter().find(|(id, _)| *id == sys).expect("a console");
    (*id, games.iter().find(|g| g.name == name).expect("a game of the card").title)
}

fn card(games: &Path) {
    for file in ["snes/Chrono Trigger (USA).sfc", "snes/Super Metroid (USA).sfc", "gb/Tetris (World).gb"] {
        put(games, file, b"");
    }
}

#[test]
fn a_scan_that_misses_a_game_keeps_its_star_in_the_file() {
    let dir = std::env::temp_dir().join(format!("solui-favourites-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let (data, games) = (dir.join("data"), dir.join("games"));
    card(&games);
    // Chrono Trigger and Tetris starred, and a game of a card that is not in the slot now.
    let first = "gb\tTetris (World)\nnes\tGone (USA)\nsnes\tChrono Trigger (USA)\n";
    put(&data, "users/1/favourites", first.as_bytes());
    solui::games::use_hidden(&data.join("hidden"));
    solui::games::open(&games);

    let mut s = State::daily();
    let mut store = Store::open(&data, &mut s);
    store.load_favourites(&mut s);
    assert_eq!(s.favs.len(), 2, "the two on the card");
    let favourites = || fs::read_to_string(data.join("users/1/favourites")).unwrap();
    store.keep(&s);
    assert_eq!(favourites(), first, "nothing changed, nothing written");

    // Tetris hidden in the web panel: the scan does not see it, and a star set afterwards writes the
    // file. Tetris keeps its line, and so does the game of the other card.
    put(&data, "hidden", b"gb\tTetris (World)\n");
    rescan(&mut s);
    assert_eq!(s.favs.len(), 1);
    s.favs.push(on_card("snes", "Super Metroid (USA)"));
    store.keep(&s);
    assert_eq!(
        favourites(),
        "gb\tTetris (World)\nnes\tGone (USA)\nsnes\tChrono Trigger (USA)\nsnes\tSuper Metroid (USA)\n"
    );

    // Shown again: its star is back, and a game unstarred goes from the file as ever.
    fs::remove_file(data.join("hidden")).unwrap();
    rescan(&mut s);
    assert_eq!(s.favs.len(), 3);
    let metroid = on_card("snes", "Super Metroid (USA)");
    s.favs.retain(|&fav| fav != metroid);
    store.keep(&s);
    assert_eq!(favourites(), first);

    // The games partition away: a scan that finds no console folder at all empties no file.
    fs::remove_dir_all(&games).unwrap();
    fs::create_dir_all(&games).unwrap();
    rescan(&mut s);
    assert!(s.favs.is_empty());
    store.keep(&s);
    assert_eq!(favourites(), first);

    // And a start without it: the file is read, none of its games is there, and a change of
    // anything else leaves it be.
    let mut other = State::daily();
    let mut store = Store::open(&data, &mut other);
    store.load_favourites(&mut other);
    assert!(other.favs.is_empty());
    other.cal = 90.0;
    store.keep(&other);
    assert_eq!(favourites(), first);

    // The card back: every star with its game.
    card(&games);
    rescan(&mut other);
    assert_eq!(other.favs.len(), 2);
    let _ = fs::remove_dir_all(&dir);
}
