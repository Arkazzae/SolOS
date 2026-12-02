//! The console's own run, on a card made here: its games, a cover next to
//! one, a sold that answers as the console's would (a shell script). Every
//! Settings row's A, the Library, a game's page, the web panel and the
//! answers coming back are built screen by screen, so a panic on the
//! console (an icon not baked, a lookup of a mockup's game) shows here.
//! Its own process: the card's games replace the mockup's for good.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use solui::input::Action::{self, *};
use solui::model::{SETTINGS, Screen, State};
use solui::screens::App;

const SOLD: &str = "#!/bin/sh
case \"$1 $2\" in
'wifi status') echo 'connected Dom 10.0.0.2' ;;
'wifi scan') echo 'network -50 wpa Dom'; echo 'network -70 open Kawiarnia' ;;
'wifi join') echo joining; echo 'connected 10.0.0.2' ;;
'cloud sync') echo 'sold: cloud: 2 sent, 0 fetched, 0 removed, 0 in conflict, 0 for the next sync' ;;
'covers ') echo 'cover 1 1'; echo 'covers 1 0' ;;
'games ') echo 'game 1 3'; echo 'games 1 2' ;;
'games find') printf 'found Chrono Trigger - Jets (USA)\\t1995\\tSquare\\tSquare\\nfinds 1\\n' ;;
'games choose') printf 'file\\tname\\tchosen\\nChrono Trigger (USA).sfc\\t%s\\t1\\n' \"$5\" > $(dirname $0)/games/snes/media/games.tsv; echo 'games 1 0' ;;
'cloud resolve') echo $3 >> $(dirname $0)/resolved ;;
'cec status') echo 'cec yes 1.0.0.0' ;;
'cec wake'|'cec standby') echo \"$*\" >> $(dirname $0)/cec ;;
'web ') echo 'ready 10.0.0.2 0715'; echo 'client Safari · iPhone'; echo 'upload 1 1 Tetris (World).gb';
  echo 'progress 50'; echo 'added gb Tetris (World).gb'; cat > /dev/null ;;
esac
";

fn card(dir: &Path) {
    let put = |path: &str, bytes: &[u8]| {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    };
    put("games/snes/Chrono Trigger (USA).sfc", b"");
    put("games/gb/Tetris (World).gb", b"");
    put("games/psx/Crash Bandicoot (USA).cue", b"FILE \"Crash Bandicoot (USA).bin\" BINARY\n");
    // A cover: 2 by 2 pixels.
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 2, 2);
    encoder.set_color(png::ColorType::Rgb);
    encoder.write_header().unwrap().write_image_data(&[255; 12]).unwrap();
    put("games/snes/media/boxart/Chrono Trigger (USA).png", &png);
    put("data/cloud/config", b"url=https://sol-cloud.example.workers.dev\ntoken=x\nconsole=c\n");
    put("sold", SOLD.as_bytes());
    fs::set_permissions(dir.join("sold"), fs::Permissions::from_mode(0o755)).unwrap();
}

/// A press, then time for sold's answers to come back.
fn press(app: &mut App, a: Action) {
    app.input(a);
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(20));
        app.passed(0.05);
    }
}

#[test]
fn the_consoles_own_run_survives_its_screens() {
    let dir = std::env::temp_dir().join(format!("solui-console-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    card(&dir);
    let mut app = App::new(Path::new("/nonexistent"), State::daily());
    app.keep_settings(&dir.join("data"));
    app.use_console(&dir.join("data"));
    app.use_games(&dir.join("games"));
    app.use_profile_saves();
    app.use_net(&dir.join("sold"));
    std::thread::sleep(Duration::from_millis(200));
    app.passed(0.1);
    assert_eq!(app.state.wifi_net.as_deref(), Some("Dom"), "sold wifi status");
    assert_eq!(app.state.cloud.as_deref(), Some("Cloudflare"), "the card's cloud");
    assert_eq!(app.state.ra, None, "no mockup account");
    assert!(solui::model::game("snes", "Chrono Trigger").is_some_and(|g| g.img.ends_with(".png")), "the cover");

    // Every row's A on every Settings page, back to Settings after each.
    for (c, cat) in SETTINGS.iter().enumerate() {
        for o in 0..cat.opts.len() {
            let s = &mut app.state;
            (s.screen, s.set_idx, s.in_page, s.set_opt, s.modal) = (Screen::Settings, c, true, o, None);
            press(&mut app, Accept);
            press(&mut app, Down);
            press(&mut app, Back);
        }
    }
    assert!(app.state.synced.is_some(), "Wyślij teraz ran sold cloud sync");

    // The power rows only ask, and the safe answer leaves the console be.
    let (c, o) = SETTINGS.iter().enumerate().find_map(|(c, cat)| cat.opts.iter().position(|o| o.id == "system.off").map(|o| (c, o))).unwrap();
    let s = &mut app.state;
    (s.screen, s.set_idx, s.in_page, s.set_opt, s.modal) = (Screen::Settings, c, true, o, None);
    press(&mut app, Accept);
    assert!(app.state.modal.is_some());
    press(&mut app, Accept);
    assert_eq!(app.state.power, None, "Zostaw is in focus");

    // The web panel: its code, a browser, a game coming.
    app.state.modal = None;
    solui::screens::go(&mut app.state, Screen::Webpanel);
    press(&mut app, Down);
    std::thread::sleep(Duration::from_millis(200));
    press(&mut app, Down);
    let panel = app.state.panel.clone().unwrap();
    assert_eq!(panel.code, "0715");
    assert!(panel.qr.is_some(), "the QR");
    press(&mut app, Back);

    // The Library, a game's page, a favourite.
    solui::screens::go(&mut app.state, Screen::Home);
    press(&mut app, NextTab);
    app.state.lib_sys = solui::model::entries().iter().position(|e| e.id == "snes").unwrap();
    for a in [Accept, X, Menu, Down, Right, Back, Back, NextTab, PrevTab, PrevTab] {
        press(&mut app, a);
    }
    let starred = solui::model::games_of_entry("fav", &app.state.favs);
    assert_eq!(starred.iter().map(|g| g.title).collect::<Vec<_>>(), ["Chrono Trigger"], "Galeria Sław has it");

    // The tables name it anew (sold games): read again, it stays a favourite, by its file.
    let tsv = "file\tname\tyear\nChrono Trigger (USA).sfc\tChrono Trigger - Edycja (USA)\t1995\n";
    fs::create_dir_all(dir.join("games/snes/media")).unwrap();
    fs::write(dir.join("games/snes/media/games.tsv"), tsv).unwrap();
    let favs_before = fs::read_to_string(dir.join("data/users/1/favourites")).unwrap();
    let (c, o) = SETTINGS.iter().enumerate().find_map(|(c, cat)| cat.opts.iter().position(|o| o.id == "games.rescan").map(|o| (c, o))).unwrap();
    let s = &mut app.state;
    (s.screen, s.set_idx, s.in_page, s.set_opt, s.modal) = (Screen::Settings, c, true, o, None);
    press(&mut app, Accept);
    let starred = solui::model::games_of_entry("fav", &app.state.favs);
    assert_eq!(starred.iter().map(|g| (g.title, g.game.year)).collect::<Vec<_>>(), [("Chrono Trigger: Edycja", 1995)]);
    assert_eq!(fs::read_to_string(dir.join("data/users/1/favourites")).unwrap(), favs_before, "kept by its file");
    assert!(fs::read_to_string(dir.join("data/users/1/favourites")).is_ok_and(|f| !f.is_empty()), "the favourite is on the card");

    // The cloud has another version of a save: its page asks which, and sold settles it.
    let saves = dir.join("data/users/1/saves/snes/Chrono Trigger (USA)");
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("sram"), b"mine").unwrap();
    fs::write(saves.join("sram.cloud"), b"theirs").unwrap();
    solui::screens::go(&mut app.state, Screen::Library);
    app.state.lib_sys = solui::model::entries().iter().position(|e| e.id == "snes").unwrap();
    for a in [Accept, Menu] {
        press(&mut app, a);
    }
    assert_eq!(app.state.modal, Some(solui::model::Modal::SaveConflict), "asked on the game's page");
    press(&mut app, Down);
    press(&mut app, Accept);
    std::thread::sleep(Duration::from_millis(200));
    app.passed(0.1);
    let resolved = fs::read_to_string(dir.join("resolved")).unwrap_or_default();
    assert!(resolved.contains("snes/Chrono Trigger (USA)/sram"), "sold cloud resolve ran: {resolved:?}");
    // As sold does: the cloud's version is a copy now, no longer in conflict.
    fs::rename(saves.join("sram.cloud"), saves.join("sram.copy")).unwrap();
    press(&mut app, Back);
    press(&mut app, Back);

    // Matched by hand from its page (Y): sold games find, then choose; the page follows the new title.
    solui::screens::go(&mut app.state, Screen::Library);
    app.state.lib_sys = solui::model::entries().iter().position(|e| e.id == "snes").unwrap();
    press(&mut app, Accept);
    press(&mut app, Menu);
    press(&mut app, Y);
    std::thread::sleep(Duration::from_millis(200));
    press(&mut app, Down);
    let found = app.state.matching.as_ref().map(|m| m.hits.iter().map(|h| h.title.clone()).collect::<Vec<_>>());
    assert_eq!(found, Some(vec!["Chrono Trigger: Jets".to_owned()]), "sold games find");
    press(&mut app, Up);
    press(&mut app, Accept);
    std::thread::sleep(Duration::from_millis(200));
    app.passed(0.1);
    assert_eq!(app.state.screen, Screen::Game);
    assert_eq!(app.state.game.map(|g| g.title), Some("Chrono Trigger: Jets"), "the page follows its file");
    assert!(solui::games::known_of("snes", "Chrono Trigger: Jets").is_some_and(|k| k.chosen));
    press(&mut app, Back);

    // Hidden from the web panel: the library leaves it out once read again; the file stays.
    fs::write(dir.join("data/hidden"), "gb\tTetris (World)\n").unwrap();
    let (c, o) = SETTINGS.iter().enumerate().find_map(|(c, cat)| cat.opts.iter().position(|o| o.id == "games.rescan").map(|o| (c, o))).unwrap();
    let s = &mut app.state;
    (s.screen, s.set_idx, s.in_page, s.set_opt, s.modal) = (Screen::Settings, c, true, o, None);
    press(&mut app, Accept);
    assert!(solui::model::game("gb", "Tetris").is_none(), "hidden");
    assert!(dir.join("games/gb/Tetris (World).gb").exists());

    // Asleep from the Xbox button held, or idle; only the Xbox button wakes it, on the same screen.
    // The walk above switched the TV's rows off: on, it sleeps and wakes with the console.
    for id in ["tv.wake", "tv.sleep", "tv.input"] {
        let (c, o) = SETTINGS.iter().enumerate().find_map(|(c, cat)| cat.opts.iter().position(|o| o.id == id).map(|o| (c, o))).unwrap();
        app.state.values[c][o] = 1;
    }
    solui::screens::go(&mut app.state, Screen::Library);
    press(&mut app, GuideHold);
    assert_eq!(app.state.screen, Screen::Asleep);
    press(&mut app, Accept);
    assert_eq!(app.state.screen, Screen::Asleep, "A does not wake it");
    press(&mut app, Guide);
    assert_eq!(app.state.screen, Screen::Library);
    // The Xbox button outside a game opens the system menu over the screen, B closes it there,
    // and its sleep row puts the console to sleep like the button held.
    press(&mut app, Guide);
    assert_eq!((app.state.screen, app.state.sys_menu), (Screen::Library, Some(0)));
    press(&mut app, Back);
    assert_eq!((app.state.screen, app.state.sys_menu), (Screen::Library, None));
    press(&mut app, Guide);
    // Sleep is the fourth row, the fifth under the game played last.
    let st = &app.state;
    let sleep = 3 + usize::from(st.setup_done && st.history && !st.empty && !solui::model::recent().is_empty());
    while app.state.sys_menu.is_some_and(|i| i < sleep) {
        press(&mut app, Down);
    }
    press(&mut app, Accept);
    assert_eq!((app.state.screen, app.state.sys_menu), (Screen::Asleep, None), "Uśpij");
    press(&mut app, Guide);
    assert_eq!(app.state.screen, Screen::Library);
    // A TV that answers over HDMI-CEC came on with the console, on its input, and slept and woke with it.
    assert!(app.state.cec);
    let cec = fs::read_to_string(dir.join("cec")).unwrap_or_default();
    let told: Vec<&str> = cec.lines().collect();
    assert_eq!(told, ["cec wake --input", "cec standby", "cec wake --input", "cec standby", "cec wake --input"]);
    // The walk above stepped the setting: 15 min, and that long idle.
    let (c, o) = SETTINGS.iter().enumerate().find_map(|(c, cat)| cat.opts.iter().position(|o| o.id == "system.sleep").map(|o| (c, o))).unwrap();
    app.state.values[c][o] = 0;
    app.state.idle = 14.0 * 60.0;
    app.passed(0.1);
    assert_eq!(app.state.screen, Screen::Library, "14 min idle");
    app.state.idle = 15.0 * 60.0;
    app.passed(0.1);
    assert_eq!(app.state.screen, Screen::Asleep, "15 min idle");
    let _ = fs::remove_dir_all(&dir);
}
