//! Sol OS's game host: runs a game on the console's display, with the pad,
//! while solui waits (docs/host.md, stage 2). solui gives up the display
//! (DRM master), starts it with the console and the game's file
//!
//!   solhost CONSOLE GAME
//!   solhost --consoles           the consoles it runs, for solui
//!
//! and takes the display back when it ends. A frame each refresh: the
//! buttons held, a frame of the core, its picture on the TV; the core runs
//! the next frame while the GPU draws and shows this one. The Xbox button
//! opens the game's menu, which solui draws (SOLHOST_MENU set): the game
//! stands still, its frame goes to /tmp, the display to solui, and solui
//! says on standard input what to do, as game_menu takes it. Without solui
//! the button ends the game. The host keeps the cartridge's own save and, for
//! cores with state support, Quick Resume (saves.rs). The host also saves on
//! SIGTERM, SIGHUP or SIGINT (the console shutting down), checked once a frame, in the menu and asleep
//! (a second one of a kind ends the host at once). Saves, the play journal (activity) and the
//! RetroAchievements account and unlocks (ra) are the current profile's (docs/ui.md): SOLHOST_SAVES is
//! the profile's saves folder when solui gives it, with activity and ra beside it; without, the host takes
//! /data/users/<id>/saves, <id> being SOL_USER, else the number in /data/user, else 1. Sound goes to HDMI, or
//! to the handheld codec as S16LE (sound.rs). Every five seconds
//! it reports the frames shown and what a frame takes: the core, its sound,
//! its picture turned into RGB565, and drawing it. SOLHOST_FRAMES ends the
//! game after that many frames, for tests with no pad; SOLHOST_SOUND=0 runs
//! it without sound. SOLHOST_BUTTONS=xbox gives the game A and B by their
//! letters rather than where the console's pad has them; SOLHOST_START says
//! where it starts: resume (Quick Resume, as without it), fresh, state-N;
//! SOLHOST_REQUIRE_STATE=1 makes a missing or rejected snapshot fatal in tests.
//! SOLHOST_SCALE how large the picture is (auto, 2x to 6x, full),
//! SOLHOST_ASPECT its shape (console, square, stretch, panorama),
//! SOLHOST_BACKGROUND what is around it (black, blur) and
//! SOLHOST_SHADER how its pixels are drawn (screen.rs), and
//! SOLHOST_EDGES the part of it the TV shows, in percent (Settings › Obraz ›
//! Krawędzie obrazu): the picture keeps within it. SOLHOST_PLAYERS names the
//! pads by player, by id, comma apart, the first player's first (solui's
//! seating); each keeps its seat in the game, and the menu's `players` line
//! (tab apart) seats them anew. SOLHOST_GAME_PLAYERS is how many players the
//! game takes, by the console's tables (a PlayStation Multitap for more than
//! two). SOLHOST_QR=0 leaves no
//! Quick Resume on the way out (Settings turn it off). SOLHOST_PAL=60 runs a
//! 50 Hz game at 60 frames a second (Gry PAL: Zawsze 60 Hz). SOLHOST_MODE=720p
//! runs the TV at 1280x720, as solui does (Obraz › Rozdzielczość). SOLHOST_RUMBLE=0 keeps
//! the pads still (Pady i gracze › Wibracje); else a game whose console rumbled rumbles
//! its players' pads. With the menu, the Xbox
//! button held puts the console to sleep: the game waits, the display has no
//! signal, until the Xbox button wakes it; so does SOLHOST_SLEEP_AFTER seconds
//! with no button touched (Usypiaj po bezczynności). Falling asleep and waking say `asleep` and
//! `awake` on standard output, for solui: the TV's standby over HDMI-CEC, and the pads.
//! SOL_DISPLAY=offscreen runs the same presentation loop on a Mesa pbuffer for PC tests;
//! SOLHOST_SHOT=FILE captures its displayed pixels before swapping SOLHOST_SHOT_FRAME (default 1).
//! On a handheld, volume/brightness and battery notices share the frontend's hardware policy;
//! short power saves and suspends, held power asks solui for its system menu, and an empty battery
//! (solui::handheld::EMPTY) leaves the game as quitting does, for solui to power off. SOLHOST_DATA is
//! the console's data directory (/data): their shared settings, the RetroAchievements sets (ra/games), and
//! the profiles' folders (users/<id>) when SOLHOST_SAVES is not given. SOLHOST_MENU_AT=FRAME opens that menu
//! once for protocol tests.
//! SOLHOST_SPEED runs the game faster (2, 4, max; Przyspieszenie in the game's menu, its `speed`
//! line): several of its frames a refresh, the last shown and heard (pace.rs), and a badge in the
//! corner; the Xbox button held with RB or RT (the handheld's Menu with R1 or R2) runs it with no
//! limit while they are. SOLHOST_PERF=1 shows the frames shown a second, the game's speed against its
//! console's and the core's time a frame there (Licznik wydajności; the menu's `perf` line), in
//! SOLHOST_LANG's language (pl, en). The Xbox button with LB (the handheld's Menu with L1) saves a
//! new state where the game is, as the menu's Zapisz stan does, without the menu, and says so a
//! moment in the corner; SOLHOST_STATES=0 (RetroAchievements' hardcore) saves none.
//! SOLHOST_QUICK_SAVE_AT=FRAME presses it once at that frame, for tests.
//! While one is logged in to RetroAchievements, the game's set is judged after every frame and each unlock
//! queued for sold and said in a notification over the game (ra.rs); SOLHOST_RA_NOTIFY=0 says none.

mod backdrop;
mod core;
mod cue;
mod native;
mod pace;
mod ra;
mod saves;
mod screen;
mod shaders;
mod sound;

#[cfg(test)]
mod handheld_tests;

use std::error::Error;
use std::io::{BufRead as _, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use solui::input::{Action, Input};
use solui::display::Display;

/// Where the four cores' clock is governed (one policy for all of them).
const GOVERNOR: &str = "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor";

/// The CPU at its full clock while a game runs, and the governor it had
/// back after: ondemand keeps a core that waits for each refresh at 600 to
/// 900 MHz, and the cores need the whole 1 GHz.
struct FullClock(Option<String>);

impl FullClock {
    fn new() -> FullClock {
        let before = std::fs::read_to_string(GOVERNOR).ok().map(|g| g.trim().to_owned());
        if before.is_some()
            && let Err(e) = std::fs::write(GOVERNOR, "performance")
        {
            eprintln!("solhost: {GOVERNOR}: {e}");
        }
        FullClock(before)
    }
}

impl Drop for FullClock {
    fn drop(&mut self) {
        if let Some(governor) = &self.0 {
            let _ = std::fs::write(GOVERNOR, governor);
        }
    }
}

/// The game first when memory runs out (512 MB on the Zero 2 W, no swap): the
/// kernel's OOM killer ends the game, and solui, the pads (bluetoothd) and
/// Wi-Fi stay. solui keeps the score it has, so with no game running the frontend,
/// the largest then, is what goes, and init starts it again.
fn first_to_go() {
    if let Err(e) = std::fs::write("/proc/self/oom_score_adj", "1000") {
        eprintln!("solhost: oom_score_adj: {e}");
    }
}

/// Unlike Instant on Linux, this clock includes time in suspend-to-RAM.
fn boot_time() -> std::io::Result<Duration> {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
}

/// Set by SIGTERM, SIGHUP and SIGINT (the console shutting down, the terminal gone, Ctrl-C): the game leaves as
/// it does on quit, its progress on the card, rather than dying with up to a minute of its save lost.
static SIGNALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    SIGNALLED.store(true, Ordering::Relaxed);
}

fn stopped() -> bool {
    SIGNALLED.load(Ordering::Relaxed)
}

/// Makes the three signals set `SIGNALLED` and nothing else. Not restarting what they interrupt lets a wait in
/// `poll` end at once; a second signal of a kind has its usual effect (SA_RESETHAND), for a host that does not
/// get to look at the flag.
fn catch_signals() {
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            action.sa_flags = libc::SA_RESETHAND;
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                eprintln!("solhost: signal {signal}: {}", std::io::Error::last_os_error());
            }
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(sys), Some(path)) = (args.next(), args.next()) else {
        if std::env::args().nth(1).as_deref() == Some("--consoles") {
            println!("{}", core::CONSOLES.join(" "));
            return Ok(());
        }
        return Err("usage: solhost CONSOLE GAME | --consoles".into());
    };
    // Only launches need the CPU and memory policy. Listing cores is read-only.
    first_to_go();
    let _clock = FullClock::new();
    // A native game is a program of its own, with its own display: no core, none of the host's.
    if native::is_native(&sys) {
        return native::run(&sys, std::path::Path::new(&path));
    }
    // Before the file: a disc's image is hundreds of MB.
    if !core::CONSOLES.contains(&sys.as_str()) {
        return Err(format!("no core for {sys} yet").into());
    }
    let mut core = core::open(&sys, std::path::Path::new(&path))?;
    let mut saves = saves::Saves::of(&sys, std::path::Path::new(&path));
    let start = std::env::var("SOLHOST_START").unwrap_or_else(|_| "resume".into());
    let restored = saves.restore(core.as_mut(), &start);
    if !restored && std::env::var("SOLHOST_REQUIRE_STATE").as_deref() == Ok("1") {
        return Err(format!("could not restore {start} for {sys}").into());
    }

    let device = solui::device::Device::this();
    let data = std::env::var_os("SOLHOST_DATA").map_or_else(|| std::path::PathBuf::from("/data"), Into::into);
    // RetroAchievements, while one is logged in and its set was fetched (ra.rs): the sets are the console's, in
    // `data`; the account, the unlocks and the queue are the profile's, beside its saves.
    let mut cheevos = saves.ra().and_then(|own| ra::Ra::start(&sys, std::path::Path::new(&path), &data, own));
    let mut unlocks: Vec<(String, String)> = Vec::new();
    let mut unlocked: Option<((String, String), Instant)> = None;
    // A handheld's settings are the console's, not a person's: read from `data` whoever is playing.
    let mut handheld = solui::handheld_run::Session::open(&device, &data, &sys);
    let p720 = std::env::var("SOLHOST_MODE").as_deref() == Ok("720p");
    let mut display = Display::open(&device, p720)?;
    let gl = display.glow();
    core.attach_gl(&|| display.glow());
    let output_size = display.size();
    let mut size = core.size();
    let word = |name| std::env::var(name).unwrap_or_default();
    let mut fit = screen::Fit {
        size: screen::Size::named(&word("SOLHOST_SCALE")),
        aspect: screen::Aspect::named(&word("SOLHOST_ASPECT")),
        background: screen::Background::named(&word("SOLHOST_BACKGROUND")),
    };
    let mut shader = screen::Shader::named(&word("SOLHOST_SHADER"));
    let edges = std::env::var("SOLHOST_EDGES").ok().and_then(|p| p.parse::<f64>().ok()).map_or(1.0, |p| p / 100.0);
    let mut screen = screen::Screen::new(&gl, shape(core.as_ref()), output_size, fit, shader, edges.clamp(0.8, 1.0))?;
    let mut frame = vec![0u16; size.0 * size.1];
    say(&format!("{sys} {path} on {}", display.name()));
    let mut sound_out = match std::env::var("SOLHOST_SOUND").as_deref() {
        Ok("0") => None,
        _ if device.handheld() => {
            let config = solui::handheld::Config::read(std::path::Path::new("/etc/sol-handheld"));
            sound::Sound::codec(&config.card).map_err(|e| say(&format!("no sound: {e}"))).ok()
        }
        _ => display.hdmi_port().and_then(|port| sound::Sound::open(port).map_err(|e| say(&format!("no sound: {e}"))).ok()),
    };

    if let Ok(lang) = std::env::var("SOLHOST_LANG") {
        solui::model::set_english(lang == "en");
    }
    // What goes over the game: on a handheld its notices; anywhere the corner (Przyspieszenie,
    // Licznik wydajności), on a TV made only once there is one, as its atlas takes memory.
    let mut overlay = if handheld.is_some() {
        Some(solui::handheld_run::Overlay::new(&gl, device.view())?)
    } else { None };
    let mut speed = pace::Speed::named(&word("SOLHOST_SPEED"));
    let mut perf = std::env::var("SOLHOST_PERF").as_deref() == Ok("1");
    // A quick save: whether states may be saved, and the last one's note and when it was saved.
    let states = core.supports_states() && std::env::var("SOLHOST_STATES").as_deref() != Ok("0");
    let mut saved: Option<(String, Instant)> = None;
    let mut quick_save_at: Option<u64> = std::env::var("SOLHOST_QUICK_SAVE_AT").ok().and_then(|n| n.parse().ok());
    // The players as solui had them, the first player's pad first; in the
    // game each keeps its seat (solui::input).
    let mut input = Input::open();
    if let Some(builtin) = handheld.as_ref().and_then(|h| h.builtin()) { input.use_builtin(builtin); }
    let seated: Vec<String> = std::env::var("SOLHOST_PLAYERS").unwrap_or_default().split(',').map(String::from).collect();
    input.seat(&seated);
    input.keep();
    // From here the game is only ever left through the end of the loop, which keeps its progress.
    catch_signals();
    eprintln!("solhost: players {}", seating(&input));
    let limit: Option<u64> = std::env::var("SOLHOST_FRAMES").ok().and_then(|n| n.parse().ok());
    let capture = std::env::var_os("SOLHOST_SHOT").map(std::path::PathBuf::from);
    let capture_at = std::env::var("SOLHOST_SHOT_FRAME").ok().and_then(|n| n.parse().ok()).unwrap_or(1);
    let menu = std::env::var_os("SOLHOST_MENU").is_some();
    let mut letters = std::env::var("SOLHOST_BUTTONS").as_deref() == Ok("xbox");
    let mut rumble = std::env::var("SOLHOST_RUMBLE").as_deref() != Ok("0");
    core.set_rumble(rumble);
    core.set_game_players(std::env::var("SOLHOST_GAME_PLAYERS").ok().and_then(|n| n.parse().ok()).unwrap_or(0));
    let mut sleep_after = std::env::var("SOLHOST_SLEEP_AFTER").ok().and_then(|s| s.parse().ok()).map(Duration::from_secs);
    // Quick Resume on leaving and on falling asleep, unless Settings turn it off (or hardcore).
    let quick_resume = std::env::var("SOLHOST_QR").as_deref() != Ok("0");
    // When the players last pressed or let go of anything.
    let (mut touched, mut held) = (Instant::now(), 0u32);
    let (mut frames, mut menus) = (0u64, 0u32);
    // A 50 Hz console runs five frames in six refreshes; the first refresh runs one. SOLHOST_PAL=60
    // runs it at 60 (Settings › Obraz › Gry PAL: Zawsze 60 Hz), faster than it was made for.
    let native_rate = core.frame_rate();
    let force_pal = std::env::var("SOLHOST_PAL").as_deref() == Ok("60");
    // Match a fixed-length reference run on another platform. This is
    // separate from the PAL setting, which must not slow down a WonderSwan.
    let one_per_refresh = limit.is_some() && std::env::var("SOLHOST_ONE_FRAME").as_deref() == Ok("1");
    let rate = pace::playback_rate(native_rate, force_pal, one_per_refresh);
    let hz = rate.round() as u32;
    let mut pace = pace::Pace::new(rate);
    let mut meter = pace::Meter::new(native_rate);
    // When the last refresh went to the screen, what its sound and picture took after the core,
    // and the core's last frame: when a fast refresh has to stop running frames.
    let (mut flipped, mut after_core, mut one_frame) = (Instant::now(), Duration::ZERO, Duration::ZERO);
    let mut last_tick = Instant::now();
    let menu_at: Option<u64> = std::env::var("SOLHOST_MENU_AT").ok().and_then(|n| n.parse().ok());
    let mut scripted_menu = false;
    let (mut shown, mut spent, mut since) = (0u32, [Duration::ZERO; 4], Instant::now());
    let mut ran_since = 0u32;
    // The picture on the screen, and the fields since one went there: a field whose picture is
    // the same is not drawn again (`same` below). The field clock: when the field after the last
    // one shown or skipped is due, so that skipping never runs the game ahead of its console.
    let (mut presented, mut skipped, mut skipped_since) = (Vec::<u16>::new(), 0u32, 0u32);
    let mut field_at = Instant::now();
    let mut partial_time = Duration::ZERO;
    let mut last_note = None::<Instant>;
    // What ends the loop other than leaving, a failure of the display or the screen: the game is saved on the
    // way out all the same, and the failure returned after.
    let mut failed: Option<Box<dyn Error>> = None;
    'play: loop {
        macro_rules! or_leave {
            ($result:expr) => {
                match $result {
                    Ok(value) => value,
                    Err(e) => {
                        failed = Some(e.into());
                        break 'play;
                    }
                }
            };
        }
        let pressed = input.wait(Some(Duration::ZERO)).to_vec();
        let mut guide = pressed.contains(&Action::Guide);
        let power = handheld.is_some() && pressed.contains(&Action::Power);
        let mut system = handheld.is_some() && pressed.contains(&Action::PowerHold);
        let hold = handheld.is_none() && pressed.contains(&Action::GuideHold);
        // A deterministic display/protocol probe, like SOLHOST_FRAMES and SOLHOST_SHOT.
        if menu && !scripted_menu && menu_at.is_some_and(|at| frames >= at) {
            scripted_menu = true;
            system = handheld.is_some();
            guide = true;
        }
        // The Xbox button with LB (the handheld's Menu with L1): a new state where the game is, with
        // the frame on the screen, without the menu; its note a moment in the corner.
        if states && (pressed.contains(&Action::QuickSave) || quick_save_at.take_if(|at| *at == frames).is_some()) {
            let note = match saves.save_state(core.as_ref(), &saves::Frame { pixels: &frame, size }, saves.played()) {
                Ok(n) => {
                    say(&format!("quick save, state {n}"));
                    solui::screens::quick_saved(n)
                }
                Err(e) => {
                    say(&format!("cannot save state: {e}"));
                    solui::model::tr("Nie udało się zapisać stanu").to_owned()
                }
            };
            saved = Some((note, Instant::now()));
        }
        let dt = last_tick.elapsed().as_secs_f32();
        last_tick = Instant::now();
        if let Some(h) = &mut handheld {
            for &a in &pressed { h.input(a); }
            h.tick(dt);
        }
        // An empty battery: the game left as the player would leave it, Quick Resume on the card,
        // before the battery cuts the power; the frontend then powers the handheld off.
        let empty = handheld.as_ref().is_some_and(|h| h.empty());
        if empty {
            eprintln!("solhost: the battery is empty, leaving the game");
        }
        if !pressed.is_empty() || input.pad() != held {
            (touched, held) = (Instant::now(), input.pad());
        }
        let idle = sleep_after.is_some_and(|after| touched.elapsed() >= after);
        if ((guide || system) && !menu) || limit.is_some_and(|n| frames >= n) || empty || stopped() {
            break;
        }
        // Handheld power, TV Guide held, or the configured idle time: the game waits in memory,
        // progress on the card before suspend. The handheld wakes only by its power button.
        if power || ((hold || idle) && menu) {
            or_leave!(display.finish());
            if let Some(out) = &mut sound_out {
                out.pause();
            }
            input.rumble([false; solui::input::PLAYERS]);
            if let Some(h) = &mut handheld { h.sleep(); }
            tell("asleep");
            if let Err(e) = display.blank() {
                say(&format!("cannot turn the display off: {e}"));
            }
            // Dark at once, then on the card as leaving puts it: Quick Resume with the frame the
            // player last saw (Start's card shows it), the cartridge save, the time, the session
            // ended. Asleep the game waits in memory as it is; a power cut meanwhile loses nothing,
            // the game coming back from Start as the first run's sleep step promises.
            let shot = saves::Frame { pixels: &frame, size };
            saves.leave(core.as_ref(), &shot, quick_resume);
            // The Xbox button wakes it, or a pad connecting back, turned on by its
            // Xbox button after solui let go of it, unless it never went.
            let (asleep, mut fewest) = (Instant::now(), input.pads());
            let asleep_boot = boot_time().ok();
            let woke = handheld.as_ref().is_some_and(|h| h.suspend());
            // A second at most: a signal between looking at the flag and waiting would not end the wait.
            while !woke && !stopped() {
                let actions = input.wait(Some(Duration::from_secs(1)));
                let wake = if handheld.is_some() {
                    actions.iter().any(|a| matches!(a, Action::Power | Action::PowerHold))
                } else { actions.iter().any(|a| matches!(a, Action::Guide | Action::GuideHold)) };
                if wake { break; }
                fewest = fewest.min(input.pads());
                if handheld.is_none() && input.pads() > fewest && asleep.elapsed() > Duration::from_secs(5) { break; }
            }
            // Shut down asleep: what is on the card is what the player left, and the screen stays dark.
            if stopped() {
                break;
            }
            if let Some(h) = &mut handheld { h.wake(); }
            let slept = asleep_boot.and_then(|at| boot_time().ok().map(|now| now.saturating_sub(at)))
                .unwrap_or_else(|| asleep.elapsed());
            core.pass_time(slept.as_secs());
            last_tick = Instant::now();
            tell("awake");
            input.flush();
            touched = Instant::now();
            // Restore the scanout buffer, or keep the handheld's native window.
            or_leave!(display.restore());
            (shown, spent, since, ran_since) = (0, [Duration::ZERO; 4], Instant::now(), 0);
            meter.restart();
            flipped = Instant::now();
            (field_at, skipped) = (flipped, 0);
            // The screen was dark: the game's picture goes back on it whatever it is.
            presented.clear();
            continue;
        }
        if guide || system {
            // The frame before is still on its way to the screen.
            or_leave!(display.finish());
            if let Some(out) = &mut sound_out {
                out.pause();
            }
            // Still while the game is.
            input.rumble([false; solui::input::PLAYERS]);
            if let Some(h) = &mut handheld { h.rumble(None, [false; solui::input::PLAYERS], false); }
            menus += 1;
            let shot = saves::Frame { pixels: &frame, size };
            // The menu is no play: the clock stops until the game runs again.
            saves.pause();
            let played = saves.played();
            let picture = (&mut shader, &mut fit);
            let pace = (&mut speed, &mut perf);
            match or_leave!(game_menu(&mut display, &gl, &mut core, &mut input, picture, pace, &mut saves, &shot, played, menus, system, quick_resume)) {
                After::Quit => break,
                after @ (After::Resume | After::Moved | After::Restart) => {
                    let after = if let After::Restart = after {
                        partial_time = Duration::ZERO;
                        last_note = None;
                        core = match restart(core, &sys, std::path::Path::new(&path), rumble, &display) {
                            Ok(core) => core,
                            // The old machine is gone: what is on the card is the menu's checkpoint.
                            Err(e) => {
                                saves.end_session();
                                saves.keep_time(saves.played());
                                return Err(e.into());
                            }
                        };
                        After::Moved
                    } else {
                        after
                    };
                    if let (After::Moved, Some(cheevos)) = (after, &mut cheevos) {
                        cheevos.reset();
                    }
                    // The host has its display back; solui's time is no game time.
                    input.flush();
                    if let Some(h) = &mut handheld {
                        h.reload();
                        if std::env::var_os("SOLHOST_DATA").is_some() {
                            rumble = h.state.setting("pad.rumble") != Some(0);
                            letters = h.state.setting("pad.buttons") == Some(1);
                            perf = h.state.setting("video.perf") == Some(1);
                            sleep_after = match h.state.setting("system.sleep") {
                                Some(0) => Some(Duration::from_secs(900)), Some(1) => Some(Duration::from_secs(1800)),
                                Some(2) => Some(Duration::from_secs(3600)), _ => None,
                            };
                            core.set_rumble(rumble);
                        }
                    }
                    last_tick = Instant::now();
                    touched = last_tick;
                    or_leave!(display.restore());
                    or_leave!(screen.set_shader(&gl, shader, shape(core.as_ref()), output_size));
                    or_leave!(screen.set_fit(&gl, fit, shape(core.as_ref()), output_size));
                    (shown, spent, since, ran_since) = (0, [Duration::ZERO; 4], Instant::now(), 0);
                    meter.restart();
                    flipped = Instant::now();
                    (field_at, skipped) = (flipped, 0);
                    // solui's menu was on the screen: the game's picture goes back over it.
                    presented.clear();
                    continue;
                }
            }
        }
        saves.run();
        let t0 = Instant::now();
        // Fast forward held on a pad (Xbox with RB or RT, the handheld's Menu with R1 or R2): as fast
        // as it goes while it is, then the menu's speed again.
        let speed = if input.fast_forward() { pace::Speed::Unlimited } else { speed };
        // Zero, one or two guest frames at normal speed. When fast forwarding,
        // extra frames only run while there is time before the refresh deadline.
        let due = pace.due(speed);
        // The field clock: a field may start at most one refresh before its time (where nothing
        // waits for the display after a field not drawn), and one behind by more than two does not
        // make up for it later. Fast, it follows the time, to start from it after.
        if hz == 60 {
            let now = Instant::now();
            if speed.fast() || now > field_at + 2 * pace::REFRESH {
                field_at = now;
            } else if now + pace::REFRESH < field_at {
                std::thread::sleep(field_at - pace::REFRESH - now);
            }
        }
        let by = pace::deadline(flipped, after_core);
        let (mut ran, mut core_time) = (0u32, Duration::ZERO);
        if due > 0 {
            core.set_players(input.seated());
            // A core with a stick takes it apart from the d-pad, each player's.
            let mut pads = if core.takes_stick() {
                core.sticks(input.sticks(), input.right_sticks());
                input.player_buttons()
            } else {
                input.players()
            };
            if matches!(sys.as_str(), "gamecube" | "dc") {
                core.triggers(input.triggers());
            }
            pads = if sys == "gamecube" {
                gamecube_buttons(pads, input.builtin_player(), letters)
            } else {
                game_buttons(pads, input.builtin_player(), letters && core.lettered())
            };
            while ran < due && (!speed.fast() || ran == 0 || pace::fits(Instant::now(), one_frame, by)) {
                let started = Instant::now();
                let complete = core.run_slice(pads);
                if let Some(outcome) = core.outcome() {
                    // Finish the session and release the display as on quit, even during fast forward.
                    failed = outcome.err().map(Into::into);
                    break 'play;
                }
                if !complete {
                    // A field can take seconds on a small board. Keep servicing the menu,
                    // signals and periodic saves without counting or playing a partial field.
                    let elapsed = started.elapsed();
                    partial_time += elapsed;
                    spent[0] += elapsed;
                    saves.keep(core.as_ref());
                    if last_note.is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
                        && let Some(note) = core.startup_note()
                    {
                        or_leave!(display.finish());
                        // A restart can leave the old game's dimensions and pixels here
                        // until the new core completes its first field.
                        if size != core.size() || screen.size() != core.size() {
                            size = core.size();
                            frame.resize(size.0 * size.1, 0);
                            or_leave!(screen.reshape(&gl, shape(core.as_ref()), output_size));
                        }
                        core.picture(&mut frame);
                        screen.draw(&gl, &frame);
                        if overlay.is_none() {
                            overlay = Some(or_leave!(solui::handheld_run::Overlay::new(&gl, device.view())));
                        }
                        let corner = solui::screens::Corner {
                            fast: None, perf: Some(note), saved: None, unlocked: None,
                        };
                        overlay.as_mut().unwrap().draw(&gl, handheld.as_ref().map(|h| &h.state), &corner, dt);
                        or_leave!(display.present());
                        last_note = Some(Instant::now());
                    }
                    continue 'play;
                }
                // Normal speed can require two emulated frames in one
                // refresh. Queue the earlier sound before it is replaced.
                if !speed.fast() && ran + 1 < due && let Some(out) = &mut sound_out {
                    let (samples, stereo) = core.audio();
                    out.play(samples, stereo, 60.0 / rate);
                }
                // After every emulated frame, fast forward's too, and in the frame's time.
                if let Some(cheevos) = &mut cheevos {
                    cheevos.frame(core.as_ref(), &mut unlocks);
                }
                one_frame = started.elapsed() + std::mem::take(&mut partial_time);
                core_time += one_frame;
                ran += 1;
            }
            if rumble {
                input.rumble(core.motors());
            }
            if let Some(h) = &mut handheld { h.rumble(input.builtin_player(), core.motors(), rumble); }
        }
        frames += 1;
        ran_since += ran;
        field_at += pace::REFRESH * ran;
        saves.keep(core.as_ref());
        let t1 = Instant::now();
        if let (true, Some(out)) = (ran > 0, &mut sound_out) {
            let (samples, stereo) = core.audio();
            if speed.fast() {
                // The last frame's sound, a refresh of it at its pitch: what plays between the
                // frames shown is skipped, as the frames are.
                let per = if stereo { 1600 } else { 800 };
                out.play(&samples[..samples.len().min(per)], stereo, 1.0);
            } else {
                out.play(samples, stereo, 60.0 / rate);
            }
        }
        let ts = Instant::now();
        // The Super Nintendo's frame changes size with the game's mode, and the screen has the size a game
        // started again gave before its first frame: so it is the screen's own size that the core's is
        // compared with, not the last frame's.
        if core.size() != size || core.size() != screen.size() {
            size = core.size();
            frame.resize(size.0 * size.1, 0);
            or_leave!(screen.reshape(&gl, shape(core.as_ref()), output_size));
        }
        core.picture(&mut frame);
        after_core = t1.elapsed();
        // The same picture as the one on the screen, at the console's own speed: a game that draws
        // every other field (Mario Kart 64, 30 frames a second) shows each frame for two refreshes,
        // and the field between them, not drawn or waited for, gives the next its time. Every
        // fourth field goes to the screen all the same, for what is drawn over the game.
        let same = ran > 0 && hz == 60 && !speed.fast() && skipped < 3 && frames != capture_at
            && presented.len() == frame.len() && presented == frame;
        if same {
            skipped += 1;
            skipped_since += 1;
            let t2 = Instant::now();
            for (sum, d) in spent.iter_mut().zip([t1 - t0, ts - t1, t2 - ts, Duration::ZERO]) {
                *sum += d;
            }
            shown += 1;
            meter.count(ran, core_time);
            continue;
        }
        // The frame before is on its way to the screen: its flip frees the
        // buffer before it, and the GPU is done with the texture.
        let flip = or_leave!(display.finish());
        let t2 = Instant::now();
        // When the frame before went to the screen, by the display's own clock when it says (KMS): a
        // refresh that ran long finds the flip done, and its deadline still counts from it.
        let since_flip = flip.map_or(Duration::ZERO, |at| solui::display::monotonic().saturating_sub(at));
        flipped = t2.checked_sub(since_flip).unwrap_or(t2);
        screen.draw(&gl, &frame);
        saved = saved.filter(|(_, at)| at.elapsed() < solui::screens::SAVED_FOR);
        // Unlocks one after the other, each its moment over the game.
        unlocked = unlocked.filter(|(_, at)| at.elapsed() < solui::screens::UNLOCKED_FOR);
        if unlocked.is_none() && !unlocks.is_empty() {
            unlocked = Some((unlocks.remove(0), Instant::now()));
        }
        let startup = core.startup_note();
        if overlay.is_none() && (startup.is_some() || perf || speed.fast() || saved.is_some() || unlocked.is_some()) {
            overlay = Some(or_leave!(solui::handheld_run::Overlay::new(&gl, device.view())));
        }
        if let Some(overlay) = &mut overlay {
            let corner = solui::screens::Corner {
                fast: speed.fast().then(|| speed.label()),
                perf: startup.or_else(|| perf.then(|| meter.reading.map_or_else(String::new, |r| r.line())).filter(|line| !line.is_empty())),
                saved: saved.as_ref().map(|(note, _)| note.clone()),
                unlocked: unlocked.as_ref().map(|(lines, _)| lines.clone()),
            };
            overlay.draw(&gl, handheld.as_ref().map(|h| &h.state), &corner, dt);
        }
        let t3 = Instant::now();
        for (sum, d) in spent.iter_mut().zip([t1 - t0, ts - t1, t2 - ts, t3 - t2]) {
            *sum += d;
        }
        if frames == capture_at && let Some(path) = &capture { or_leave!(display.capture(&gl, path)); }
        or_leave!(display.present());
        presented.clone_from(&frame);
        skipped = 0;

        shown += 1;
        meter.count(ran, core_time);
        if since.elapsed() >= Duration::from_secs(5) {
            let fps = f64::from(shown) / since.elapsed().as_secs_f64();
            let [_, sound, picture, draw] = spent.map(|d| d.as_secs_f64() * 1e3 / f64::from(shown));
            // The core's time by the frames it ran: fast, several a refresh.
            let core = spent[0].as_secs_f64() * 1e3 / f64::from(ran_since.max(1));
            let queued = sound_out.as_ref().map_or(String::new(), |s| {
                format!("; sound queued {:.0} ms", s.queued_ms())
            });
            let fast = if speed.fast() {
                format!("; fast, {:.1} frames a refresh", f64::from(ran_since) / f64::from(shown))
            } else { String::new() };
            let same = if skipped_since > 0 { format!("; {skipped_since} the same picture, not drawn again") } else { String::new() };
            eprintln!(
                "solhost: {fps:.1} fps; a frame: core {core:.1} ms, sound {sound:.1} ms, picture {picture:.1} ms, \
                 drawing {draw:.1} ms{queued}{fast}{same}"
            );
            (shown, spent, since, ran_since, skipped_since) = (0, [Duration::ZERO; 4], Instant::now(), 0, 0);
        }
    }
    let shot = saves::Frame { pixels: &frame, size };
    saves.leave(core.as_ref(), &shot, quick_resume);
    if let Some(e) = failed {
        return Err(e);
    }
    // The last frame's flip, before its buffer goes.
    display.finish()?;
    Ok(())
}

fn swap_buttons(pad: u32, one: Action, other: Action) -> u32 {
    let (a, b) = (one.bit(), other.bit());
    let swapped = if pad & a != 0 { b } else { 0 } | if pad & b != 0 { a } else { 0 };
    pad & !(a | b) | swapped
}

/// The pad's buttons for the game by their letters (SOLHOST_BUTTONS=xbox,
/// Settings › Pady i gracze › Przyciski w grach): the cores put the console's
/// buttons where they sit on its pad, the Xbox's bottom one its bottom one
/// (Nintendo's B), so A and B change places and A is A; X and Y too (the
/// Super Nintendo's).
fn by_letters(pad: u32) -> u32 {
    swap_buttons(swap_buttons(pad, Action::Accept, Action::Back), Action::X, Action::Y)
}

/// Input normalises the handheld to its printed letters. The cores expect Xbox positions:
/// undo that normalisation for its seat. Its Nintendo letters then already match Nintendo cores;
/// letter mode swaps only external Xbox pads. Positional cores still need the handheld swap.
fn game_buttons(mut pads: [u32; solui::input::PLAYERS], builtin: Option<usize>, letters: bool) -> [u32; solui::input::PLAYERS] {
    for (p, pad) in pads.iter_mut().enumerate() {
        if builtin == Some(p) || letters { *pad = by_letters(*pad); }
    }
    pads
}

/// On GameCube the bottom button already means A. For printed letters only B and X
/// change places. The built-in pad reports printed letters even in positional mode.
fn gamecube_buttons(mut pads: [u32; solui::input::PLAYERS], builtin: Option<usize>, letters: bool) -> [u32; solui::input::PLAYERS] {
    for (i, pad) in pads.iter_mut().enumerate() {
        if letters {
            *pad = swap_buttons(*pad, Action::Back, Action::X);
        } else if builtin == Some(i) {
            *pad = by_letters(*pad);
        }
    }
    pads
}

/// The core's frame as the screen takes it: its size, its pixels' shape and
/// its TV lines, for Skalowanie and Proporcje.
fn shape(core: &dyn core::Core) -> screen::Shape {
    screen::Shape { size: core.size(), aspect: core.aspect(), square: core.square_aspect(), lines: core.lines() }
}

/// A line for whoever looks: standard error, and the kernel's log (dmesg),
/// which keeps it when solui runs the host from the console's init, whose
/// standard error nobody reads.
fn say(line: &str) {
    eprintln!("solhost: {line}");
    let _ = std::fs::write("/dev/kmsg", format!("solhost: {line}\n"));
}

/// A line for solui, on standard output as the menu's are: `asleep` and `awake`, which put the
/// TV on standby and wake it over HDMI-CEC and let go of the pads. Said for whoever looks too.
/// Written with writeln, not println: a pipe solui has closed is no reason to panic, and a panic aborts.
fn tell(line: &str) {
    say(line);
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// How the game's menu ended.
enum After {
    Resume,
    /// Resumed after a state was loaded: RetroAchievements' counts start over.
    Moved,
    /// The game is to start again, from a core made anew (`restart`), and go on as Moved.
    Restart,
    Quit,
}

/// The game's menu, which solui draws over the game's frame: the frame goes
/// to /tmp, the display to solui, and a line to standard output,
///
///   menu FRAME WIDTH HEIGHT SAVES PLAYED [DISC COUNT]
///
/// (tab between them; SAVES the game's saves directory, PLAYED its seconds).
/// Held power on a handheld sends system-menu instead, with the same fields.
/// Only then does the game's progress go to the card (its system menu can power
/// off while this host waits): an N64's state takes the Zero 2 W's card 0.55 s,
/// which the player sees the menu through, not the game standing still before it.
/// Then solui's commands, a line each on standard input: save (a new state
/// of the game as it stands, answered "saved N"), disc N (swap, answered
/// "disc N" or "disc-failed", still paused), load N, reset (the game
/// started over, its cartridge save kept), shader NAME (Wygląd obrazu),
/// picture SIZE ASPECT BACKGROUND (Skalowanie, Proporcje, Tło), speed 1|2|4|max (Przyspieszenie),
/// perf 1|0 (Licznik wydajności), resume, quit. Loading, starting
/// over and resuming take the display back; quitting, or solui gone, ends
/// the game.
#[allow(clippy::too_many_arguments)]
fn game_menu(
    display: &mut Display,
    gl: &glow::Context,
    core: &mut Box<dyn core::Core>,
    input: &mut Input,
    (shader, fit): (&mut screen::Shader, &mut screen::Fit),
    (speed, perf): (&mut pace::Speed, &mut bool),
    saves: &mut saves::Saves,
    frame: &saves::Frame,
    played: u64,
    menus: u32,
    system: bool,
    quick_resume: bool,
) -> Result<After, Box<dyn Error>> {
    let opened = Instant::now();
    let shot = std::env::temp_dir().join(format!("solhost-{}-{menus}.ppm", std::process::id()));
    let mut out = std::io::stdout();
    let handed: Result<(), Box<dyn Error>> = (|| {
        std::fs::write(&shot, saves::ppm(frame, played))?;
        display.release(gl)?;
        let (w, h) = frame.size;
        let kind = if system { "system-menu" } else { "menu" };
        let discs = core.discs().map_or_else(String::new, |(n, count)| format!("\t{n}\t{count}"));
        writeln!(out, "{kind}\t{}\t{w}\t{h}\t{}\t{played}{discs}", shot.display(), saves.dir().display())?;
        out.flush()?;
        Ok(())
    })();
    let told = opened.elapsed().as_secs_f64() * 1e3;
    // Written even when solui could not be told: the game's progress does not hang on that.
    saves.checkpoint(core.as_ref(), frame, quick_resume);
    say(&format!("menu: solui told in {told:.1} ms, on the card in {:.1} ms", opened.elapsed().as_secs_f64() * 1e3));
    handed?;
    let mut line = String::new();
    let after = loop {
        // Solui gone, or the console shutting down: the game ends, with the checkpoint above on the card.
        if !next_command(&mut line) {
            break After::Quit;
        }
        let mut words = line.trim_end().split('\t');
        match (words.next(), words.next()) {
            (Some("disc"), number) => {
                let n = number.and_then(|s| s.parse().ok()).unwrap_or(0);
                match core.change_disc(n) {
                    Ok(()) => {
                        writeln!(out, "disc\t{n}")?;
                        out.flush()?;
                        // Leaving directly from this menu must resume with the new disc.
                        if quick_resume {
                            saves.checkpoint(core.as_ref(), frame, true);
                        }
                    }
                    Err(why) => {
                        say(&format!("cannot change to disc {n}: {why}"));
                        writeln!(out, "disc-failed")?;
                        out.flush()?;
                    }
                }
            }
            (Some("save"), _) => {
                match saves.save_state(core.as_ref(), frame, played) {
                    Ok(n) => writeln!(out, "saved\t{n}")?,
                    Err(_) => writeln!(out, "save-failed")?,
                }
                out.flush()?;
            }
            (Some("load"), Some(n)) => {
                let state = n.parse().map_err(|_| format!("no state {n}"));
                break after_load(state.and_then(|n| saves.load_state(core.as_mut(), n)));
            }
            (Some("reset"), _) => break After::Restart,
            // Ustaw graczy in the menu: the pads by player, then the menu goes on.
            (Some("players"), _) => {
                input.seat(&line.trim_end().split('\t').skip(1).map(String::from).collect::<Vec<_>>());
                eprintln!("solhost: players {}", seating(&input));
            }
            // Wygląd obrazu in the menu: the shader for the next frame, then the menu goes on.
            (Some("shader"), Some(s)) => {
                *shader = screen::Shader::named(s);
            }
            // Skalowanie, Proporcje and Tło in the menu: how the next frame fills the screen.
            (Some("picture"), Some(size)) => {
                let (aspect, background) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
                let (size, aspect) = (screen::Size::named(size), screen::Aspect::named(aspect));
                *fit = screen::Fit { size, aspect, background: screen::Background::named(background) };
            }
            // Przyspieszenie and Licznik wydajności: from the next frame, then the menu goes on.
            (Some("speed"), Some(word)) => *speed = pace::Speed::named(word),
            (Some("perf"), Some(on)) => *perf = on == "1",
            (Some("resume"), _) => break After::Resume,
            (Some("quit"), _) => break After::Quit,
            _ => eprintln!("solhost: the menu said {:?}", line.trim_end()),
        }
    };
    let _ = std::fs::remove_file(&shot);
    if let After::Resume | After::Moved | After::Restart = after {
        display.take()?;
    }
    Ok(after)
}

/// The game started over (the menu's reset): a core made anew from its file, with the cartridge save of the one
/// that ran, which is newer than the card's when the last write failed. The old core goes before the new one is
/// made: the file is read again, and two machines at once would be the session's peak of memory (512 MB, no swap).
/// The display is the host's again: a core that draws on the GPU gets its context as at the start.
fn restart(
    old: Box<dyn core::Core>,
    sys: &str,
    game: &std::path::Path,
    rumble: bool,
    display: &Display,
) -> Result<Box<dyn core::Core>, String> {
    let sram = old.sram();
    drop(old);
    let mut core = core::open(sys, game)?;
    core.set_rumble(rumble);
    core.set_game_players(std::env::var("SOLHOST_GAME_PLAYERS").ok().and_then(|n| n.parse().ok()).unwrap_or(0));
    if let Some(sram) = sram
        && let Err(e) = core.try_load_sram(&sram)
    {
        eprintln!("solhost: the cartridge's save: {e}");
    }
    core.attach_gl(&|| display.glow());
    Ok(core)
}

/// How the menu ends after a state was asked for: the game goes on from it, moved; or, when it could not be read
/// (another version of the core, a file gone or cut short), from where it was, which nothing counted so far
/// (RetroAchievements) forgets.
fn after_load(loaded: Result<(), String>) -> After {
    match loaded {
        Ok(()) => After::Moved,
        Err(e) => {
            eprintln!("solhost: {e}");
            After::Resume
        }
    }
}

/// The lines solui sends, read by a thread of their own: the standard library begins a read that a signal
/// interrupted again, so waiting for a command on standard input itself could not end on one.
fn command_lines() -> &'static Mutex<Receiver<String>> {
    static LINES: OnceLock<Mutex<Receiver<String>>> = OnceLock::new();
    LINES.get_or_init(|| {
        let (to, from) = std::sync::mpsc::channel();
        let reader = std::thread::Builder::new().name("commands".into()).spawn(move || {
            let mut stdin = std::io::stdin().lock();
            loop {
                let mut line = String::new();
                if !matches!(stdin.read_line(&mut line), Ok(n) if n > 0) || to.send(line).is_err() {
                    break;
                }
            }
        });
        // Without the thread nothing is ever heard: as solui gone.
        if let Err(e) = reader {
            eprintln!("solhost: commands: {e}");
        }
        Mutex::new(from)
    })
}

/// The next line solui sends, in `line`; false when it has closed the pipe or a signal asks the game to end.
fn next_command(line: &mut String) -> bool {
    line.clear();
    let Ok(lines) = command_lines().lock() else { return false };
    loop {
        if stopped() {
            return false;
        }
        match lines.recv_timeout(Duration::from_millis(250)) {
            Ok(next) => {
                *line = next;
                return true;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return false,
        }
    }
}

/// Who plays as whom, for the log: each player's pad by id, - for none.
fn seating(input: &Input) -> String {
    input.seats().map(|s| s.map_or("-", |s| s.id)).join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_that_does_not_load_leaves_the_game_where_it_was() {
        assert!(matches!(after_load(Ok(())), After::Moved));
        assert!(matches!(after_load(Err("state-3: too short".into())), After::Resume));
    }

    #[test]
    fn gamecube_letters_exchange_only_b_and_x() {
        let [a, b, x, y] = [Action::Accept, Action::Back, Action::X, Action::Y].map(Action::bit);
        assert_eq!(gamecube_buttons([a, b, x, y], Some(1), true), [a, x, b, y]);
        assert_eq!(gamecube_buttons([a, b, x, y], Some(2), false), [a, b, y, y]);
        assert_eq!(gamecube_buttons([a, b, x, y], None, false), [a, b, x, y]);
    }

    #[test]
    fn letters_swap_a_and_b() {
        let pad = Action::Accept.bit() | Action::Up.bit() | Action::X.bit();
        assert_eq!(by_letters(pad), Action::Back.bit() | Action::Up.bit() | Action::Y.bit());
        assert_eq!(by_letters(by_letters(pad)), pad);
    }

    #[test]
    fn the_builtin_pad_keeps_its_letters_in_any_seat_without_a_double_swap() {
        let a = Action::Accept.bit() | Action::Up.bit() | Action::X.bit();
        let b = Action::Back.bit() | Action::Up.bit() | Action::Y.bit();
        assert_eq!(game_buttons([a; 4], Some(2), false), [a, a, b, a]);
        assert_eq!(game_buttons([a; 4], Some(2), true), [b; 4]);
        assert_eq!(game_buttons([a; 4], None, false), [a; 4]);
        assert_eq!(game_buttons([a; 4], None, true), [b; 4]);
    }
}
