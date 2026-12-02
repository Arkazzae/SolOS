//! Profiles on the console's own run (docs/ui.md): what is one person's is read from the
//! current profile's directory, and a switch reads the other's, writes nothing of the first into the
//! second, and hears nothing that sold was asked for the first. Its own process, as the card's games
//! replace the mockup's; the tests take turns, as the catalog is one for the process.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use solui::input::{Action::*, Seat};
use solui::model::{self, HostCmd, NetAsk, Play, Playing, Screen, Start, State};
use solui::screens::App;
use solui::users;

static TURN: Mutex<()> = Mutex::new(());

fn put(dir: &Path, path: &str, bytes: &[u8]) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// A card made here: two games, and two profiles. The first has Chrono Trigger starred, played for two
/// hours and a session in the journal; the second, called Ania, Tetris starred, played ten minutes, and a
/// RetroAchievements account. The old places (/data/saves, /data/favourites, /data/ra/account) hold
/// what is nobody's now.
fn card(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("solui-profiles-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    put(&dir, "games/snes/Chrono Trigger (USA).sfc", b"");
    put(&dir, "games/gb/Tetris (World).gb", b"");
    let data = |path: &str, text: &str| put(&dir, &format!("data/{path}"), text.as_bytes());
    data("users/1/favourites", "snes\tChrono Trigger (USA)\n");
    data("users/1/saves/snes/Chrono Trigger (USA)/time", "7200\n");
    data("users/1/activity", &format!("{}\t3000\tsnes\tChrono Trigger (USA)\n", model::now() - 3600));
    data("users/2/profile", "name=Ania\nkey=ania\n");
    data("users/2/favourites", "gb\tTetris (World)\n");
    data("users/2/saves/gb/Tetris (World)/time", "600\n");
    data("users/2/ra/account", "ania\tsecret\n");
    data("users/2/ra/points", "100\n");
    data("favourites", "gb\tTetris (World)\nsnes\tChrono Trigger (USA)\n");
    data("saves/gb/Tetris (World)/time", "99999\n");
    data("ra/account", "nobody\tsecret\n");
    dir
}

/// The console's run on the card, the games and the current profile's saves read.
fn run(dir: &Path) -> App {
    let data = dir.join("data");
    let mut app = App::new(Path::new("/nonexistent"), State::daily());
    app.keep_settings(&data);
    app.use_console(&data);
    app.use_games(&dir.join("games"));
    app.use_profile_saves();
    app
}

fn starred(app: &App) -> Vec<&'static str> {
    app.state.favs.iter().map(|&(_, title)| title).collect()
}

/// A game of the card by its console and file name: how the state names it.
fn on_card(sys: &str, name: &str) -> (&'static str, &'static str) {
    let catalog = model::catalog();
    let (id, games) = catalog.systems.iter().find(|(id, _)| *id == sys).expect("a console");
    (*id, games.iter().find(|g| g.name == name).expect("a game of the card").title)
}

#[test]
fn a_switch_reads_the_other_profile_and_writes_nothing_of_the_first_into_it() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = card("switch");
    let data = dir.join("data");
    let mut app = run(&dir);

    // The first profile's own, and nothing of the old places.
    assert_eq!((app.state.user, app.state.profiles.len()), (1, 2));
    assert_eq!(starred(&app), ["Chrono Trigger"]);
    assert_eq!(model::time_of("snes", "Chrono Trigger"), Some(7200));
    assert_eq!(model::time_of("gb", "Tetris"), None, "not the old /data/saves");
    assert_eq!(model::time_in(model::Period::All).iter().map(|p| p.1).collect::<Vec<_>>(), ["Chrono Trigger"]);
    assert_eq!(model::time_in(model::Period::Week).len(), 1, "the journal beside the saves");
    assert_eq!(app.state.ra, None, "not /data/ra/account");
    assert_eq!(app.saves_root(), Some(data.join("users/1/saves")));
    assert_eq!(fs::read_to_string(data.join("user")).unwrap(), "1\n", "the start says which");

    // Nothing to switch to, nowhere, or while a game is loaded.
    assert!(!app.switch_user(1) && !app.switch_user(9) && !app.switch_user(0));
    app.state.playing = Some(waiting());
    assert!(!app.switch_user(2), "a game with no host to leave it");
    app.state.playing = None;
    assert_eq!((app.state.user, fs::read_to_string(data.join("user")).unwrap()), (1, "1\n".to_owned()));

    // The second: its favourites, saves, play time, journal and account; Start.
    app.state.screen = Screen::Settings;
    assert!(app.switch_user(2));
    assert_eq!(fs::read_to_string(data.join("user")).unwrap(), "2\n", "/data/user names it");
    assert_eq!((app.state.user, app.state.screen), (2, Screen::Home));
    assert_eq!(starred(&app), ["Tetris"]);
    assert_eq!(model::time_of("gb", "Tetris"), Some(600));
    assert_eq!(model::time_of("snes", "Chrono Trigger"), None);
    assert_eq!(model::time_in(model::Period::Week).len(), 0, "no journal of its own");
    assert!(app.state.history);
    assert_eq!(app.state.ra, Some(("ania".to_owned(), 100)));
    assert_eq!(app.saves_root(), Some(data.join("users/2/saves")));

    // A star set here goes to this profile's file, and the switch back writes nothing of it to the first.
    app.state.favs.push(on_card("snes", "Chrono Trigger (USA)"));
    assert!(app.switch_user(1));
    assert_eq!(fs::read_to_string(data.join("users/1/favourites")).unwrap(), "snes\tChrono Trigger (USA)\n");
    assert_eq!(
        fs::read_to_string(data.join("users/2/favourites")).unwrap(),
        "gb\tTetris (World)\nsnes\tChrono Trigger (USA)\n"
    );
    assert_eq!(starred(&app), ["Chrono Trigger"]);
    assert_eq!(app.state.ra, None);
    // And a star taken off in the first leaves the second its own.
    app.state.favs.clear();
    assert!(app.switch_user(2));
    assert_eq!(fs::read_to_string(data.join("users/1/favourites")).unwrap(), "");
    assert_eq!(starred(&app).len(), 2);
    let kept = fs::read_to_string(data.join("favourites")).unwrap();
    assert_eq!(kept, "gb\tTetris (World)\nsnes\tChrono Trigger (USA)\n", "the old file is nobody's, and left be");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_run_with_given_saves_keeps_them_through_a_switch() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = card("given");
    let data = dir.join("data");
    let given = dir.join("given-saves");
    put(&dir, "given-saves/gb/Tetris (World)/time", b"42\n");
    let mut app = App::new(Path::new("/nonexistent"), State::daily());
    app.keep_settings(&data);
    app.use_console(&data);
    app.use_games(&dir.join("games"));
    app.use_saves(&given);
    assert_eq!(model::time_of("gb", "Tetris"), Some(42));
    assert!(app.switch_user(2));
    assert_eq!((model::time_of("gb", "Tetris"), app.saves_root()), (Some(42), Some(given)), "SOLHOST_SAVES stays");
    assert_eq!(starred(&app), ["Tetris"], "the favourites are the profile's all the same");
    let _ = fs::remove_dir_all(&dir);
}

/// sold answers `ra status` only once the test lets it (a file appears), as a slow network would.
const SOLD: &str = "#!/bin/sh
case \"$1 $2\" in
'wifi status') echo 'connected Dom 10.0.0.2' ;;
'games ') echo 'games 1 0' ;;
'cec status') echo 'cec no' ;;
'ra status') while [ ! -e \"$(dirname $0)/release\" ]; do sleep 0.05; done; echo 'ra nobody 5'; echo 'queue 2' ;;
esac
";

#[test]
fn what_sold_answers_for_the_profile_before_is_not_heard() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = card("answers");
    put(&dir, "sold", SOLD.as_bytes());
    fs::set_permissions(dir.join("sold"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut app = run(&dir);
    app.use_net(&dir.join("sold"));
    std::thread::sleep(Duration::from_millis(300));
    app.passed(0.1);
    assert_eq!(app.state.wifi_net.as_deref(), Some("Dom"));

    // Asked for the first profile, the answer still to come when the second is chosen.
    app.state.net_asks.push(NetAsk::RaStatus);
    app.passed(0.0);
    std::thread::sleep(Duration::from_millis(200));
    app.state.wifi_net = None;
    assert!(app.switch_user(2));
    fs::write(dir.join("release"), b"").unwrap();
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(100));
        app.passed(0.1);
    }
    assert_eq!(app.state.ra, Some(("ania".to_owned(), 100)), "the account is Ania's, not the one the answer names");
    assert_eq!(app.state.ra_queue, 0);
    assert_eq!(app.state.wifi_net.as_deref(), Some("Dom"), "the console's own questions are asked again");
    // The answers of commands started after the switch are heard.
    app.state.net_asks.push(NetAsk::RaStatus);
    app.passed(0.0);
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(100));
        app.passed(0.1);
    }
    assert_eq!(app.state.ra, Some(("nobody".to_owned(), 5)), "sold says so for the current one");
    let _ = fs::remove_dir_all(&dir);
}

/// Settings on the Profile page with the row in focus: the section and the row by their ids.
fn focus(app: &mut App, row: &str) {
    let cats = model::settings(&app.state);
    let page = cats.iter().position(|c| c.name == "Profile").expect("the Profile section");
    let at = cats[page].opts.iter().position(|o| o.id == row).expect("a row of Profile");
    let s = &mut app.state;
    (s.screen, s.set_idx, s.in_page, s.set_opt, s.modal, s.sys_menu) = (Screen::Settings, page, true, at, None, None);
    // A press the row takes and does nothing with, for the page to be built again.
    app.input(Right);
}

fn names(app: &App) -> Vec<String> {
    app.state.profiles.iter().map(users::display_name).collect()
}

fn text(app: &App, shown: &str) -> bool {
    app.dump().contains(&format!("\"{shown}\""))
}

#[test]
fn profiles_are_added_renamed_and_deleted_in_settings() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = card("manage");
    let data = dir.join("data");
    let mut app = run(&dir);
    assert_eq!(names(&app), ["Profil 1", "Ania"]);
    focus(&mut app, "user.1");
    assert!(text(&app, "Aktywny") && text(&app, "Ania") && text(&app, "Profil 1"), "a row each, the current one active");
    assert!(text(&app, "Usuń profil") && text(&app, "Dodaj profil") && text(&app, "Zmień nazwę"));

    // Dodaj profil: the keyboard titled Nazwa profilu; what is typed becomes the name; the new profile is current.
    focus(&mut app, "user.add");
    app.input(Accept);
    assert_eq!(app.state.screen, Screen::ProfileName);
    assert!(text(&app, "Nazwa profilu"));
    assert_eq!(app.state.profile_name, "");
    app.input(Accept);
    app.input(Right);
    app.input(Accept);
    assert_eq!(app.state.profile_name, "qw", "typed with the keyboard's keys");
    app.state.profile_name = "Bartek".into();
    app.input(NextPage);
    assert_eq!(names(&app), ["Profil 1", "Ania", "Bartek"]);
    let bartek = users::read(&data, 3);
    assert_eq!((bartek.name.as_str(), bartek.key.as_str()), ("Bartek", "bartek"));
    assert_eq!((app.state.user, fs::read_to_string(data.join("user")).unwrap()), (3, "3\n".to_owned()));
    assert!(starred(&app).is_empty() && model::time_of("gb", "Tetris").is_none(), "an empty profile");
    let list = (app.state.screen, app.state.in_page, app.state.set_opt);
    assert_eq!(list, (Screen::Settings, true, 2), "the list, on the new one");

    // An empty name is allowed: the profile is Profil N. B on the keyboard makes nothing.
    focus(&mut app, "user.add");
    app.input(Accept);
    app.input(NextPage);
    assert_eq!((names(&app).last().map(String::as_str), app.state.user), (Some("Profil 4"), 4));
    assert_eq!(users::read(&data, 4).key, "p4");
    focus(&mut app, "user.add");
    app.input(Accept);
    app.input(Back);
    assert_eq!((app.state.profiles.len(), app.state.screen, users::ids(&data).len()), (4, Screen::Settings, 4));

    // Zmień nazwę: the keyboard with the current name; the key stays; a name is no longer than 24 characters.
    focus(&mut app, "user.rename");
    app.input(Accept);
    assert_eq!((app.state.screen, app.state.profile_name.as_str()), (Screen::ProfileName, ""));
    app.state.profile_name = "x".repeat(40);
    app.input(Down);
    assert_eq!(app.state.profile_name.chars().count(), 24, "cut as it is typed");
    app.input(NextPage);
    let renamed = users::read(&data, 4);
    assert_eq!((renamed.name.chars().count(), renamed.key.as_str()), (24, "p4"));
    focus(&mut app, "user.rename");
    app.input(Accept);
    assert_eq!(app.state.profile_name.chars().count(), 24, "the keyboard starts with the name");
    app.state.profile_name = "Celina".into();
    app.input(Menu);
    assert_eq!(names(&app)[3], "Celina");
    assert_eq!(users::read(&data, 4).key, "p4", "a key never changes");

    // Usuń profil asks first, the safe answer in focus.
    focus(&mut app, "user.delete");
    app.input(Accept);
    assert_eq!((app.state.modal, app.state.focus), (Some(model::Modal::ProfileDelete), 1));
    assert!(text(&app, "Usunąć profil Celina?") && text(&app, "Jego zapisy, ulubione i dziennik znikną z konsoli."));
    assert!(text(&app, "Usuń") && text(&app, "Anuluj"));
    app.input(Accept);
    assert_eq!((app.state.modal, users::ids(&data).len()), (None, 4), "Anuluj");
    focus(&mut app, "user.delete");
    app.input(Accept);
    app.input(Back);
    assert_eq!((app.state.modal, users::ids(&data).len()), (None, 4), "B");
    // Deleted: its directory goes, the lowest left is current, and the list is shown.
    fs::create_dir_all(data.join("users/4/saves/gb/Tetris (World)")).unwrap();
    focus(&mut app, "user.delete");
    app.input(Accept);
    app.input(Up);
    app.input(Accept);
    assert!(!data.join("users/4").exists(), "its saves went with it");
    assert_eq!(names(&app), ["Profil 1", "Ania", "Bartek"]);
    assert_eq!((app.state.user, fs::read_to_string(data.join("user")).unwrap()), (1, "1\n".to_owned()));
    assert_eq!((app.state.screen, app.state.in_page), (Screen::Settings, true));
    assert_eq!(starred(&app), ["Chrono Trigger"], "the lowest profile's own");
    // The others, down to one: that one stays, and there is no row to offer.
    for _ in 0..2 {
        focus(&mut app, "user.delete");
        app.input(Accept);
        app.input(Up);
        app.input(Accept);
    }
    assert_eq!((users::ids(&data), app.state.user), (vec![3], 3), "the lowest left each time");
    assert_eq!(fs::read_to_string(data.join("user")).unwrap(), "3\n");
    focus(&mut app, "user.1");
    assert!(!text(&app, "Usuń profil"), "not offered for the only profile");
    focus(&mut app, "user.delete");
    app.input(Accept);
    assert_eq!((app.state.modal, users::ids(&data)), (None, vec![3]), "A on it does nothing");
    assert_eq!(app.state.profiles.len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_profile_in_the_list_is_switched_to_with_a() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = card("list");
    let data = dir.join("data");
    let mut app = run(&dir);
    focus(&mut app, "user.1");
    app.input(Accept);
    assert_eq!((app.state.user, app.state.screen), (1, Screen::Settings), "the active one stays");
    focus(&mut app, "user.2");
    app.input(Accept);
    assert_eq!((app.state.user, app.state.screen), (2, Screen::Home));
    assert_eq!(fs::read_to_string(data.join("user")).unwrap(), "2\n");
    assert_eq!(starred(&app), ["Tetris"]);
    assert!(text(&app, "Ania"), "Start says whose it is beside the status");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_pad_is_bound_to_a_profile_from_its_own_row() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = card("pad");
    let data = dir.join("data");
    let mut app = run(&dir);
    // The TV's remote and a keyboard come with no id, the handheld's own buttons are no pad to bind.
    for who in [None, Some(solui::input::BUILTIN.to_owned())] {
        app.state.pressed_by = who;
        focus(&mut app, "user.pad");
        assert!(!text(&app, "Ten pad wybiera ten profil"), "no row for it");
        app.input(Accept);
        assert!(users::list(&data).iter().all(|p| p.pads.is_empty()));
    }
    let pad = "aa:bb:cc:dd:ee:ff";
    app.state.pressed_by = Some(pad.to_owned());
    focus(&mut app, "user.pad");
    assert!(text(&app, "Ten pad wybiera ten profil") && text(&app, "Nie"));
    assert!(text(&app, "Konsola włączona tym padem otwiera ten profil."), "its help");
    app.input(Accept);
    assert_eq!(users::profile_of(&data, pad), Some(1));
    assert!(text(&app, "Tak"));
    // Taken from the profile that had it by another's.
    assert!(app.switch_user(2));
    focus(&mut app, "user.pad");
    assert!(text(&app, "Nie"), "it chooses the first, not this");
    app.input(Accept);
    assert_eq!(users::profile_of(&data, pad), Some(2));
    assert!(users::read(&data, 1).pads.is_empty());
    app.input(Accept);
    assert_eq!(users::profile_of(&data, pad), None, "A again lets it go");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_system_menu_has_the_profile_with_two_and_start_says_whose_it_is() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = card("menu");
    let data = dir.join("data");
    let mut app = run(&dir);
    assert!(app.switch_user(2));
    app.input(Guide);
    assert_eq!(app.state.sys_menu, Some(0));
    assert!(text(&app, "Profil: Ania"), "the row");
    let row = 2 + usize::from(!model::recent().is_empty());
    app.state.sys_menu = Some(row);
    app.input(Accept);
    assert_eq!((app.state.screen, app.state.in_page, app.state.sys_menu), (Screen::Settings, true, None));
    assert!(text(&app, "Aktywny"), "the section's list");
    assert_eq!(app.state.set_opt, 1, "on the current profile");
    // In English.
    app.state.set_setting("system.lang", 1);
    app.state.screen = Screen::Home;
    app.input(Guide);
    assert!(text(&app, "Profile: Ania") && !text(&app, "Profil: Ania"));
    app.state.set_setting("system.lang", 0);
    app.input(Back);

    // With one profile none of it shows but Settings' section.
    fs::remove_dir_all(data.join("users/2")).unwrap();
    let mut app = run(&dir);
    assert_eq!(app.state.profiles.len(), 1);
    app.input(Guide);
    assert!(!app.dump().contains("Profil: "), "no row with one profile");
    app.input(Back);
    assert!(!text(&app, "Profil 1"), "Start says nothing of whose it is");
    let _ = fs::remove_dir_all(&dir);
}

fn seat(id: &str) -> [Option<Seat<'_>>; 4] {
    [Some(Seat { id, label: "Xbox Wireless Controller" }), None, None, None]
}

fn two<'a>(first: &'a str, second: &'a str) -> [Option<Seat<'a>>; 4] {
    [Some(Seat { id: first, label: "" }), Some(Seat { id: second, label: "" }), None, None]
}

fn waiting() -> Playing {
    Playing { sys: "snes", title: "Chrono Trigger", seed: 0, at: "1 min".into(), frame: None, dir: None }
}

/// Whether the console said whose profile it switched to.
fn told(app: &App) -> Option<String> {
    app.state.toast.iter().chain(&app.state.toasts).map(|t| t.title.clone()).find(|title| title.starts_with("Profil: "))
}

#[test]
fn the_first_pad_that_turns_the_console_on_chooses_its_profile() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = card("choose");
    let data = dir.join("data");
    users::bind_pad(&data, 2, "aa:bb:cc:dd:ee:ff").unwrap();
    users::bind_pad(&data, 1, "11:22:33:44:55:66").unwrap();

    // At the start, the pad that connects, during the boot screen: Start is Ania's when it comes.
    let mut app = run(&dir);
    app.state.screen = Screen::Boot;
    app.pads_now(1, seat("aa:bb:cc:dd:ee:ff"));
    assert_eq!((app.state.user, app.state.screen), (2, Screen::Boot), "the boot screen goes on");
    assert_eq!(told(&app).as_deref(), Some("Profil: Ania"));
    assert_eq!(fs::read_to_string(data.join("user")).unwrap(), "2\n");
    assert_eq!(starred(&app), ["Tetris"]);
    // One that comes later never switches.
    app.pads_now(2, two("aa:bb:cc:dd:ee:ff", "11:22:33:44:55:66"));
    app.state.pressed_by = Some("11:22:33:44:55:66".to_owned());
    app.input(Right);
    assert_eq!(app.state.user, 2);

    // A pad bound to none changes nothing, and it was the first: the next one does not switch either.
    fs::write(data.join("user"), "1\n").unwrap();
    let mut app = run(&dir);
    app.pads_now(1, seat("99:99:99:99:99:99"));
    assert_eq!(app.state.user, 1);
    app.pads_now(2, two("99:99:99:99:99:99", "aa:bb:cc:dd:ee:ff"));
    assert_eq!((app.state.user, told(&app)), (1, None));
    // One bound to the current profile changes nothing.
    let mut app = run(&dir);
    app.pads_now(1, seat("11:22:33:44:55:66"));
    assert_eq!((app.state.user, told(&app)), (1, None));

    // The handheld's own buttons are no pad that chooses; the TV's remote has no id.
    let mut app = run(&dir);
    app.pads_now(1, seat(solui::input::BUILTIN));
    app.state.pressed_by = None;
    app.input(Right);
    assert_eq!(app.state.user, 1);
    app.state.pressed_by = Some("aa:bb:cc:dd:ee:ff".to_owned());
    app.input(Right);
    assert_eq!((app.state.user, app.state.screen), (2, Screen::Home), "the first pad that presses");
    assert_eq!(told(&app).as_deref(), Some("Profil: Ania"));

    // Woken by a pad's Xbox button: asleep, then awake, its profile.
    fs::write(data.join("user"), "1\n").unwrap();
    let mut app = run(&dir);
    app.state.pressed_by = Some("11:22:33:44:55:66".to_owned());
    app.input(Right);
    solui::screens::sleep_now(&mut app.state);
    assert_eq!(app.state.screen, Screen::Asleep);
    app.state.pressed_by = Some("aa:bb:cc:dd:ee:ff".to_owned());
    app.input(Guide);
    assert_eq!((app.state.user, app.state.screen), (2, Screen::Home));
    assert_eq!(told(&app).as_deref(), Some("Profil: Ania"));

    // Asleep before any pad chose: one that connects meanwhile does not switch, the one that wakes it does.
    fs::write(data.join("user"), "1\n").unwrap();
    let mut app = run(&dir);
    solui::screens::sleep_now(&mut app.state);
    app.pads_now(1, seat("aa:bb:cc:dd:ee:ff"));
    assert_eq!((app.state.user, app.state.screen), (1, Screen::Asleep));
    app.state.pressed_by = Some("aa:bb:cc:dd:ee:ff".to_owned());
    app.input(Guide);
    assert_eq!((app.state.user, app.state.screen), (2, Screen::Home));

    // Nothing switches while a game is loaded, and the chance is gone with it.
    fs::write(data.join("user"), "1\n").unwrap();
    let mut app = run(&dir);
    app.state.playing = Some(waiting());
    app.state.screen = Screen::InGame;
    app.pads_now(1, seat("aa:bb:cc:dd:ee:ff"));
    assert_eq!((app.state.user, app.state.playing.is_some(), app.take_host()), (1, true, None));
    app.state.playing = None;
    app.pads_now(1, seat("aa:bb:cc:dd:ee:ff"));
    assert_eq!(app.state.user, 1);
    let _ = fs::remove_dir_all(&dir);
}

fn a_game() -> Play {
    Play {
        sys: "snes",
        title: "Chrono Trigger",
        file: PathBuf::from("/nonexistent/game.sfc"),
        letters: false,
        start: Start::Fresh,
        scale: "fit",
        aspect: "native",
        background: "black",
        shader: "sharp",
        edges: 100.0,
        quick_resume: true,
        pal_60: false,
        rumble: true,
        sleep_after: None,
        players: 2,
        perf: false,
        english: false,
        states: true,
        ra_notify: true,
    }
}

#[test]
fn a_game_waiting_in_the_host_is_left_before_the_switch() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = card("waiting");
    let data = dir.join("data");
    let mut app = run(&dir);
    app.use_host(None);
    let playing = waiting();
    app.state.playing = Some(playing.clone());
    app.state.screen = Screen::InGame;
    assert!(app.switch_user(2), "it will");
    assert_eq!(app.take_host(), Some(HostCmd::Quit), "the game goes first, with its Quick Resume");
    assert_eq!((app.state.user, fs::read_to_string(data.join("user")).unwrap()), (1, "1\n".to_owned()), "not yet");
    // The host ended: the profile that played, then the other's Start.
    app.played(&a_game(), true);
    assert_eq!((app.state.user, app.state.screen), (2, Screen::Home));
    assert_eq!(fs::read_to_string(data.join("user")).unwrap(), "2\n");
    assert_eq!(starred(&app), ["Tetris"]);

    // The system menu's row over a waiting game leaves it, and the list is shown when it has ended.
    app.state.playing = Some(playing);
    app.state.screen = Screen::InGame;
    app.state.sys_menu = Some(0);
    app.input(Down);
    assert!(text(&app, "Profil: Ania"), "the menu over the game has the row");
    // Graj dalej, Start, Wi-Fi, Pady i gracze, then Profil.
    app.state.sys_menu = Some(4);
    app.input(Accept);
    assert_eq!(app.take_host(), Some(HostCmd::Quit));
    app.played(&a_game(), true);
    assert_eq!((app.state.screen, app.state.in_page, app.state.user), (Screen::Settings, true, 2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_handheld_has_the_section_after_its_pads() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = card("handheld");
    let data = dir.join("data");
    let mut app = App::new(Path::new("/nonexistent"), State::daily());
    app.use_device(&solui::device::Device::of_board("tsp", true));
    app.keep_settings(&data);
    app.use_console(&data);
    app.use_games(&dir.join("games"));
    app.use_profile_saves();
    let order: Vec<&str> = model::settings(&app.state).iter().map(|c| c.name).collect();
    let pads = order.iter().position(|&name| name == "Pady i gracze").unwrap();
    assert_eq!(order[pads + 1], "Profile");
    focus(&mut app, "user.2");
    assert!(text(&app, "Ania") && text(&app, "Aktywny"));
    app.input(Accept);
    assert_eq!((app.state.user, app.state.screen), (2, Screen::Home));
    assert!(text(&app, "Ania"), "Start says whose it is");
    // The mockup's state has no section: no profiles to list.
    let mock = State::daily();
    assert!(mock.profiles.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

/// The texts of the section are in the dictionary: the screens say them in English too, the rows' own
/// (model.rs) as well as those the screens write.
#[test]
fn the_profile_screens_speak_english() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = card("english");
    let mut app = run(&dir);
    app.state.set_setting("system.lang", 1);
    app.state.pressed_by = Some("aa:bb:cc:dd:ee:ff".to_owned());
    focus(&mut app, "user.pad");
    for shown in ["Profiles", "Active", "Add a profile", "Rename", "This pad chooses this profile", "No", "Delete profile", "Profile 1"] {
        assert!(text(&app, shown), "{shown}");
    }
    assert!(text(&app, "The console opens this profile when this pad turns it on."), "the help");
    assert!(text(&app, "Each person’s saves, favourites and journal, kept apart."), "the section's line");
    focus(&mut app, "user.delete");
    app.input(Accept);
    for shown in ["Delete the profile Profile 1?", "Its saves, favourites and journal will be removed from the console.", "Delete", "Cancel"] {
        assert!(text(&app, shown), "{shown}");
    }
    focus(&mut app, "user.add");
    app.input(Accept);
    assert!(text(&app, "Profile name"));
    app.input(Back);
    app.state.set_setting("system.lang", 0);
    let _ = fs::remove_dir_all(&dir);
}

/// For pictures of the screens (solui --headless --profiles): the profiles of a data directory show, and
/// nothing else of the console's own run comes with them; a setting is set by its id from --state.
#[test]
fn the_profiles_show_without_the_consoles_own_run() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = card("shots");
    let data = dir.join("data");
    fs::write(data.join("user"), "2\n").unwrap();
    let mut state = State::daily();
    assert!(state.set("setting.system.lang", "1"));
    assert_eq!(state.setting("system.lang"), Some(1));
    state.set("setting.system.lang", "0");
    let mut app = App::new(Path::new("/nonexistent"), state);
    assert!(!text(&app, "Profile") && app.state.profiles.is_empty(), "the mockup has no section");
    app.use_profiles(&data);
    assert_eq!((app.state.console, app.state.user, app.state.profiles.len()), (false, 2, 2));
    focus(&mut app, "user.1");
    assert!(text(&app, "Aktywny") && text(&app, "Ania"));
    app.input(Guide);
    assert!(text(&app, "Profil: Ania"));
    assert!(!app.switch_user(1), "nothing is switched from here: the directory is not the app's");
    let _ = fs::remove_dir_all(&dir);
}
