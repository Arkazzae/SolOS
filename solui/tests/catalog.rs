//! The catalog of the card's games is freed when the next one is shown, and a scan that finds the card as it
//! was shows the same one. Its own process, as the card's games replace the mockup's.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use solui::model;

fn put(dir: &Path, path: &str) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"").unwrap();
}

#[test]
fn a_catalog_is_freed_when_the_next_one_is_shown() {
    let dir = std::env::temp_dir().join(format!("solui-catalog-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    put(&dir, "snes/Chrono Trigger (USA).sfc");
    solui::games::open(&dir);
    let first = Arc::downgrade(&model::catalog());
    assert_eq!(first.strong_count(), 1, "only the screens' own");

    // Nothing new on the card: the one shown stays, and no other is made.
    assert!(solui::games::rescan());
    assert!(Arc::ptr_eq(&first.upgrade().unwrap(), &model::catalog()));

    // A game more: another catalog, and the one before goes with the last that held it.
    put(&dir, "gb/Tetris (World).gb");
    let held = model::catalog();
    assert!(solui::games::rescan());
    assert_eq!(model::total(), 2);
    assert!(first.upgrade().is_some(), "still held");
    drop(held);
    assert!(first.upgrade().is_none(), "freed with the last that held it");
    // And the games' texts stay as they are for the rest of the run: the same lists are reused.
    let list = model::games_of("snes").as_ptr();
    put(&dir, "gb/Zzz (World).gb");
    assert!(solui::games::rescan());
    assert!(std::ptr::eq(list, model::games_of("snes").as_ptr()), "a console's list that did not change");
    let _ = fs::remove_dir_all(&dir);
}
