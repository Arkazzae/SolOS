//! Sol OS frontend renderer: the UI, driven by a pad, the TV
//! remote or a keyboard, on the real display path (KMS page flips on HDMI,
//! EGL/GLES 2 on GBM or the handheld's framebuffer), and benchmarks of its drawing model.
//!
//! A frame is drawn only when something changed or still moves; otherwise
//! it sleeps until input comes. Each frame is animated for the moment it
//! will be shown (from the kernel's vblank timestamps) and built on the CPU
//! while the GPU still draws the one before; it is drawn once that one's
//! flip comes, and flipped. When drawing every frame, it reports every 120
//! frames the refresh rate, the CPU's time for a frame (building and handing
//! it to the GPU) and the refreshes it missed. The first frame's time goes
//! to the kernel log.
//!
//!   solui [ui | stress N | stress-flat N | stress-tex N] [--assets DIR]
//!         [--bench] [--demo] [--rgb565] [--zoom N] [--linear] [--frames N]
//!         [--shot FILE.ppm] [--shot-frame N]
//!   solui --headless [SCENE] [--assets DIR] [--do ACTION,...] --shot FILE.ppm
//!         [--dump FILE.json] [--layers] [--repeat N]
//!   solui ui [--state KEY=VALUE]... [--data DIR] [--games DIR] [--host PROGRAM]
//!         [--trace FILE]
//!
//! --bench draws every frame, even with nothing moving; --demo also walks
//! the focus about Start on its own, to measure the frames that
//! move. The stress scenes always draw every frame. --frames stops after
//! that many frames (by default it runs until stopped).
//!
//! --headless draws off screen, with no display or input devices, on the
//! console or a PC (Mesa's surfaceless EGL): it waits for the pictures,
//! presses the --do buttons (left, right, a, b, lb, x, menu, guide-hold...,
//! or ev:NAME for a hardware event of the mockup's, as ev:pad-off), each
//! followed by the motion it starts played out to rest, and writes the
//! frame that is left to --shot. Same drawing code as on the TV, so a
//! frame can be compared with the mockup's own shots. --dump
//! writes the ui scene's boxes and styles, as the mockup's shot mode does.
//! --layers prints the frame's draw calls: each pass of each layer, its
//! quads and the megapixels they cover, which is what the GPU's time
//! follows (docs/ui.md has the costs). --repeat builds the frame N
//! times more and prints the CPU time it takes on average: on a PC, a
//! guide to the Pi's.
//! --state starts the ui scene in a state of the mockup's, by the names of
//! its S (homeRow=1; setting.system.lang=1 sets a setting by its id); it says
//! which it does not know yet. --profiles DIR (with --headless) shows the
//! profiles in DIR/users as the console's own run would (Settings' section, the
//! system menu's row, Start's name), and nothing else of its run: for pictures
//! of their screens.
//!
//! The scenes: ui, the UI ported from the mockup (screens/), the default;
//! and the benchmarks.
//!
//! Its pictures come from DIR (/data/solui by default), as in the mockup.
//!
//! On the display (not --headless) the ui scene keeps its settings in the
//! data directory (--data, /data by default): DIR/settings, read at the
//! start and written when one changes, and whether the saves' cloud is
//! linked (DIR/cloud/config). See docs/ui.md.
//! It shows the games in the games folder (--games, /games when there is
//! one): each console's folder, by the setup's names (src/games.rs), read
//! again when the disk or the card comes back. Without one, the mockup's
//! games; --headless shows them unless --games is given. A game launched
//! runs in the game host (--host, /usr/bin/solhost when there is one, with
//! the console and the game's file): solui gives it the display and the
//! buttons, waits, and takes them back. --trace writes each press, frame
//! drawn, flip and the memory in use to FILE (tools/trace.py reads it).
//! SOLUI_SHOT_ON=FILE, for tests on the console: solui looks for FILE
//! twice a second, and when it is there draws the screen as it is, writes
//! it to FILE.ppm and removes FILE (what the TV shows, seen over SSH).
//! SOL_DISPLAY=offscreen runs the same frame loop on a Mesa pbuffer for PC runtime tests.


use std::error::Error;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use glow::HasContext;

use solui::model::Cec;
use solui::scene::{self, Scene};
use solui::{batch, display, gl, images, input};

/// One of the --do steps: a button, or a hardware event of the mockup's.
enum Step {
    Press(input::Action),
    Event(String),
}

struct Args {
    scene: Scene,
    /// Stop after this many frames; 0 for never.
    frames: u64,
    shot: Option<String>,
    /// Which frame --shot saves.
    shot_frame: u64,
    assets: PathBuf,
    /// Where the ui scene keeps its settings, on the display only.
    data: PathBuf,
    /// --headless: the data directory whose profiles it shows (App::use_profiles).
    profiles: Option<PathBuf>,
    /// The card's games, on the console's own run (the mockup's when none).
    games: Option<PathBuf>,
    /// The game host, which runs a game when one is launched.
    host: Option<PathBuf>,
    /// Where each press, frame, flip and the memory in use go, for finding
    /// slow frames and leaks.
    trace: Option<PathBuf>,
    demo: bool,
    bench: bool,
    rgb565: bool,
    /// Magnification of the stress-tex picture, and its filter.
    zoom: u32,
    linear: bool,
    headless: bool,
    /// Pressed in order by --headless, or hardware events (ev:NAME).
    actions: Vec<Step>,
    /// Where --headless writes the boxes on screen (the ui scene's).
    dump: Option<String>,
    /// --headless prints the frame's draw calls.
    layers: bool,
    /// --headless builds the frame this many times more, timed.
    repeat: u64,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        scene: Scene::Ui(Vec::new()),
        frames: 0,
        shot: None,
        shot_frame: 60,
        assets: PathBuf::from("/data/solui"),
        data: PathBuf::from("/data"),
        profiles: None,
        games: None,
        host: None,
        trace: None,
        demo: false,
        bench: false,
        rgb565: false,
        zoom: 1,
        linear: false,
        headless: false,
        actions: Vec::new(),
        dump: None,
        layers: false,
        repeat: 0,
    };
    let mut it = std::env::args().skip(1);
    let number = |v: Option<String>| -> Result<u64, String> {
        v.ok_or("missing number")?.parse().map_err(|e| format!("{e}"))
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "ui" => args.scene = Scene::Ui(Vec::new()),
            "--state" => {
                let set = it.next().ok_or("missing key=value")?;
                let (k, v) = set.split_once('=').ok_or(format!("not key=value: {set}"))?;
                match &mut args.scene {
                    Scene::Ui(sets) => sets.push((k.to_owned(), v.to_owned())),
                    _ => return Err("--state goes after ui".into()),
                }
            }
            "stress" => args.scene = Scene::Stress(number(it.next())? as u32),
            "stress-flat" => args.scene = Scene::StressFlat(number(it.next())? as u32),
            "stress-tex" => args.scene = Scene::StressTex(number(it.next())? as u32),
            "--rgb565" => args.rgb565 = true,
            "--zoom" => args.zoom = number(it.next())?.max(1) as u32,
            "--linear" => args.linear = true,
            "--demo" => args.demo = true,
            "--bench" => args.bench = true,
            "--assets" => args.assets = PathBuf::from(it.next().ok_or("missing directory")?),
            "--data" => args.data = PathBuf::from(it.next().ok_or("missing directory")?),
            "--profiles" => args.profiles = Some(PathBuf::from(it.next().ok_or("missing directory")?)),
            "--games" => args.games = Some(PathBuf::from(it.next().ok_or("missing directory")?)),
            "--host" => args.host = Some(PathBuf::from(it.next().ok_or("missing program")?)),
            "--trace" => args.trace = Some(PathBuf::from(it.next().ok_or("missing file")?)),
            "--frames" => args.frames = number(it.next())?,
            "--shot" => args.shot = Some(it.next().ok_or("missing file")?),
            "--shot-frame" => args.shot_frame = number(it.next())?,
            "--headless" => args.headless = true,
            "--dump" => args.dump = Some(it.next().ok_or("missing file")?),
            "--layers" => args.layers = true,
            "--repeat" => args.repeat = number(it.next())?,
            "--do" => {
                for name in it.next().ok_or("missing actions")?.split(',').filter(|s| !s.is_empty()) {
                    args.actions.push(match name.strip_prefix("ev:") {
                        Some(event) => Step::Event(event.to_owned()),
                        None => Step::Press(input::Action::named(name).ok_or(format!("unknown action {name}"))?),
                    });
                }
            }
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    Ok(args)
}

/// The --demo walk: each action, then the seconds until the next. The quick
/// runs are what holding a direction down does.
const DEMO: &[(input::Action, f32)] = {
    use input::Action::*;
    &[
        (Right, 0.5),
        (Right, 0.5),
        (Right, 0.6),
        (Left, 0.12),
        (Left, 0.6),
        (Left, 0.7),
        (Down, 0.5),
        (Right, 0.12),
        (Right, 0.12),
        (Right, 0.12),
        (Right, 0.12),
        (Right, 0.12),
        (Right, 0.6),
        (Right, 0.5),
        (Left, 0.12),
        (Left, 0.12),
        (Left, 0.12),
        (Left, 0.12),
        (Left, 0.12),
        (Left, 0.12),
        (Left, 0.7),
        (Left, 0.7),
        (Up, 0.7),
    ]
};

/// Frame statistics over one reporting window.
struct Stats {
    period: Duration,
    flips: Vec<Duration>,
    render_sum: Duration,
    render_max: Duration,
    /// Of the render time, the CPU's: stepping, building the quads.
    build_sum: Duration,
    frames: u32,
    /// Quads and draw calls in the last frame.
    counts: (usize, usize),
}

impl Stats {
    fn report(&mut self) {
        let (fps, missed) = match (self.flips.first(), self.flips.last()) {
            (Some(&first), Some(&last)) if self.flips.len() > 1 => {
                let span = (last - first).as_secs_f64();
                let refreshes = (span / self.period.as_secs_f64()).round() as usize;
                ((self.flips.len() - 1) as f64 / span, refreshes.saturating_sub(self.flips.len() - 1))
            }
            _ => (0.0, 0),
        };
        println!(
            "{:6.2} fps  render avg {:5.2} ms  max {:5.2} ms  cpu avg {:5.2} ms  missed {:3}  quads {}  draws {}",
            fps,
            self.render_sum.as_secs_f64() * 1e3 / self.frames.max(1) as f64,
            self.render_max.as_secs_f64() * 1e3,
            self.build_sum.as_secs_f64() * 1e3 / self.frames.max(1) as f64,
            missed,
            self.counts.0,
            self.counts.1,
        );
        let last = self.flips.last().copied();
        self.flips.clear();
        self.flips.extend(last);
        self.render_sum = Duration::ZERO;
        self.render_max = Duration::ZERO;
        self.build_sum = Duration::ZERO;
        self.frames = 0;
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = parse_args().map_err(|e| {
        format!("{e}\nusage: solui [ui | stress N | stress-flat N | stress-tex N] [--assets DIR] [--bench] [--demo] [--rgb565] [--zoom N] [--linear] [--frames N] [--shot FILE.ppm] [--shot-frame N]\n       solui --headless [SCENE] [--assets DIR] [--profiles DIR] [--do ACTION,...] --shot FILE.ppm [--dump FILE.json] [--layers] [--repeat N]")
    })?;
    // The machine: the TV's view, or a handheld's, larger on its small screen.
    let device = solui::device::Device::this();
    solui::ui::set_view(device.view());
    if args.headless {
        return headless(&args);
    }

    let started = Instant::now();
    // The game host, /usr/bin/solhost unless another is given.
    let host = args.host.clone().or_else(|| Path::new("/usr/bin/solhost").is_file().then(|| PathBuf::from("/usr/bin/solhost")));
    let p720 = read_settings(&args.data).lines().any(|l| l.trim() == "video.resolution=720p");
    let mut display = display::Display::open(&device, p720)?;
    let (w, h) = display.size();
    let t_gl = started.elapsed();
    let gl = display.glow();
    // The UI's own size, which it lays out in and the batch maps onto the screen.
    let (wf, hf) = solui::ui::view();
    let mut batch = batch::Batch::new(&gl, wf, hf)?;
    let t_batch = started.elapsed();
    let mut images = images::Images::new(&gl, args.rgb565, !args.linear)?;
    let (pw, ph) = (1920 / args.zoom, 1080 / args.zoom);
    // The console's own games, from /games unless another folder is given;
    // with them, none of the mockup's, not even on the screens built before
    // the card is read (their pictures would be asked for in vain).
    let games = args.games.clone().or_else(|| Path::new("/games").is_dir().then(|| PathBuf::from("/games")));
    if games.is_some() {
        solui::model::set_catalog(solui::model::Catalog {
            systems: Vec::new(),
            new: Vec::new(),
            files: Vec::new(),
            recent: &[],
            space: None,
            played: Vec::new(),
            activity: Vec::new(),
        });
    }
    let mut prepared = scene::prepare(&args.scene, &gl, &mut images, &args.assets, pw, ph);
    if let scene::Prepared::Ui(app) = &mut prepared {
        // A handheld's own settings and hardware, before the card's settings are read into them.
        app.use_device(&device);
        app.keep_settings(&args.data);
        app.use_console(&args.data);
        if let Some(dir) = games {
            app.use_games(&dir);
        }
        if let Some(host) = &host {
            // The games played, from the host's saves: those of the current profile, which a switch
            // of profile changes, unless SOLHOST_SAVES puts them elsewhere (as the host takes it).
            match std::env::var_os("SOLHOST_SAVES") {
                Some(saves) => app.use_saves(Path::new(&saves)),
                None => app.use_profile_saves(),
            }
            // The consoles it runs; an older host that does not say runs all.
            let said = std::process::Command::new(host).arg("--consoles").output().ok().filter(|o| o.status.success());
            let runs = said.map(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().map(String::from).collect());
            app.use_host(runs);
        }
        // The console's Wi-Fi, through sold.
        if Path::new(SOLD).is_file() {
            app.use_net(Path::new(SOLD));
        }
    }
    let t_scene = started.elapsed();
    eprintln!(
        "solui: started in {} ms: EGL {} ms, programs and atlas {} ms, scene {} ms",
        t_scene.as_millis(),
        t_gl.as_millis(),
        (t_batch - t_gl).as_millis(),
        (t_scene - t_batch).as_millis()
    );

    let period = display.period();
    let mut stats = Stats {
        period,
        flips: Vec::with_capacity(256),
        render_sum: Duration::ZERO,
        render_max: Duration::ZERO,
        build_sum: Duration::ZERO,
        frames: 0,
        counts: (0, 0),
    };
    // The clock of the kernel's vblank timestamps.
    let monotonic = || {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    };
    let origin = monotonic();
    let mut input = input::Input::open();
    // A handheld's own pad: Player 1, its buttons by their letters (/etc/sol-handheld).
    if let scene::Prepared::Ui(app) = &prepared
        && let Some(hw) = app.hardware_of().filter(|hw| hw.simulated().is_none())
    {
        let c = &hw.config;
        input.use_builtin(input::Builtin { name: c.pad.clone(), swap_ab: c.pad_swap_ab, swap_xy: c.pad_swap_xy });
    }
    // The pads the console knows, in their players' order, from the start before.
    let pads_file = args.data.join("pads");
    let console = matches!(&prepared, scene::Prepared::Ui(app) if app.state.console);
    let mut pads_kept = if console { std::fs::read_to_string(&pads_file).unwrap_or_default() } else { String::new() };
    input.prefer(pads_kept.lines().map(String::from).collect());
    let continuous = args.bench || args.demo || !matches!(args.scene, Scene::Ui(_));
    let mut last_flip: Option<Duration> = None;
    let mut last_shown = Duration::ZERO;
    let mut demo = DEMO.iter().cycle();
    let mut demo_at = 1.0;
    let mut last_pass = Instant::now();
    let mut changed = true;
    // Pictures are on their way to the atlas.
    let mut loading = true;
    let mut moving = false;
    let mut frame = 0;
    let mut trace = args.trace.as_ref().map(Trace::create).transpose()?;
    // A game in the game host, while it runs (and its menu is open).
    let mut hosted: Option<Hosted> = None;
    // Asleep: the display's CRTC off, the TV without a signal, nothing drawn.
    let mut dark = false;
    // A frame asked for over SSH (SOLUI_SHOT_ON): looked for twice a second.
    let shot_on = std::env::var_os("SOLUI_SHOT_ON").map(PathBuf::from);
    let mut shoot = false;

    while args.frames == 0 || frame < args.frames {
        if let Some(trace) = &mut trace {
            trace.memory();
        }
        // Not while the GPU may still draw from the atlas (below, after the flip).
        if !display.pending() {
            let (arrived, more) = receive(&mut prepared, &gl, &mut images, &mut trace);
            (changed, loading) = (changed | arrived, more);
        }
        // Asleep until input comes, but looking for pictures while they load.
        // Asleep until input comes or the screen next changes by itself.
        let timeout = if continuous || changed || moving {
            Some(Duration::ZERO)
        } else if loading {
            Some(period)
        } else {
            scene::wake_in(&prepared)
        };
        let timeout = match (&shot_on, timeout) {
            (Some(_), None) => Some(Duration::from_millis(500)),
            (Some(_), Some(t)) => Some(t.min(Duration::from_millis(500))),
            (None, t) => t,
        };
        let actions = input.wait(timeout).to_vec();
        // The time the wait took goes to the clocks before the presses that ended it: a press touches the
        // console, so the wait is no idle time after it, and what a press puts up (a notification, waking)
        // was not there while the loop waited, however long that was.
        changed |= scene::passed(&mut prepared, last_pass.elapsed().as_secs_f32());
        last_pass = Instant::now();
        let by = input.pressed_by().to_vec();
        input.greet();
        if input.reordered() && console {
            let order: String = input.order().iter().map(|id| format!("{id}\n")).collect();
            if order != pads_kept {
                match solui::store::write_atomic(&pads_file, order.as_bytes()) {
                    Ok(()) => pads_kept = order,
                    Err(e) => eprintln!("solui: {}: {e}", pads_file.display()),
                }
            }
        }
        // The pads as they are now: the status and the players follow them.
        if let scene::Prepared::Ui(app) = &mut prepared {
            changed |= app.pads_now(input.pads(), input.seats());
        }
        for (i, &action) in actions.iter().enumerate() {
            let pressed = Instant::now();
            // Whose press it is, for Ustaw graczy.
            if let scene::Prepared::Ui(app) = &mut prepared {
                app.state.pressed_by = by.get(i).cloned().flatten();
            }
            let took = scene::input(&mut prepared, action);
            changed |= took;
            if let Some(trace) = &mut trace {
                let ms = pressed.elapsed().as_secs_f64() * 1e3;
                match &prepared {
                    scene::Prepared::Ui(app) if took => {
                        let [store, build, layout, rest] = app.rebuilt.map(|d| d.as_secs_f64() * 1e3);
                        let parts = format!("store {store:.2} build {build:.2} layout {layout:.2} rest {rest:.2}");
                        trace.line(format_args!("press {action:?} {ms:.2} {parts}"));
                    }
                    _ => trace.line(format_args!("press {action:?} {ms:.2}")),
                }
            }
        }
        // Ustaw graczy: a pad buzzes as it takes its number, and the seating
        // chosen goes to the pads here and, from the game's menu, to the host.
        if let scene::Prepared::Ui(app) = &mut prepared {
            for id in std::mem::take(&mut app.state.buzz) {
                input.buzz(&id);
            }
            if let Some(ids) = app.state.reseat.take() {
                input.seat(&ids);
                if let Some(h) = &mut hosted {
                    h.players(&ids);
                }
                changed |= app.pads_now(input.pads(), input.seats());
            }
        }
        // Another resolution set: the frontend starts again in it (sol-frontend
        // runs it again), the 1 to 3 s of black Settings speak of.
        if let scene::Prepared::Ui(app) = &prepared
            && app.state.console
            && !app.state.handheld
            && (app.state.setting("video.resolution") == Some(1)) != p720
        {
            eprintln!("solui: the resolution changed, starting again");
            break;
        }
        // Asked for a frame: the screen drawn again, and written once drawn.
        if !shoot && shot_on.as_ref().is_some_and(|f| f.exists()) {
            (shoot, changed) = (true, true);
        }
        // What changes by itself goes by the clock, asleep or not.
        changed |= scene::passed(&mut prepared, last_pass.elapsed().as_secs_f32());
        last_pass = Instant::now();
        // Asleep: the signal off once the last frame is shown; awake: back on
        // with that frame, then drawn as ever.
        let asleep = matches!(&prepared, scene::Prepared::Ui(app) if app.state.screen == solui::model::Screen::Asleep);
        if asleep && !dark {
            if let Some(at) = display.finish()? { stats.flips.push(at); }
            if let Err(e) = display.blank() {
                eprintln!("solui: cannot turn the display off: {e}");
            }
            dark = true;
        } else if !asleep && dark {
            display.restore()?;
            dark = false;
            last_flip = None;
            stats.flips.clear();
        }
        if dark {
            // Nothing is drawn, so nothing moves: the last frame's motion would keep the loop
            // polling flat out for the whole sleep.
            (changed, moving) = (false, false);
            continue;
        }
        if !(continuous || changed || moving) {
            continue;
        }

        // Animate for when this frame will be on screen: a refresh after the
        // last flip (two with a frame still on its way), or after now if there
        // was none just before (waking up, when the first step is one refresh
        // long).
        let now = monotonic();
        let ahead = if display.pending() { 2 } else { 1 };
        let recent = last_flip.filter(|&flip| now < flip + (ahead + 1) * period);
        let shown_at = recent.unwrap_or(now) + ahead * period;
        let dt = if recent.is_some() { shown_at.saturating_sub(last_shown) } else { period };
        last_shown = shown_at;
        let t = (shown_at - origin).as_secs_f32();
        if recent.is_none() {
            // Time asleep is not missed refreshes.
            stats.flips.clear();
        }

        let begin = Instant::now();
        if args.demo {
            while demo_at <= t {
                let &(action, after) = demo.next().unwrap();
                scene::input(&mut prepared, action);
                demo_at += after;
            }
        }
        moving = scene::step(&mut prepared, dt.as_secs_f32());
        // A game launched, or its menu's pick: the display and the buttons
        // go to the game host until it opens the menu or the game ends, then
        // come back to this frame on screen. A state is saved with the menu
        // still on screen.
        if let (scene::Prepared::Ui(app), Some(host)) = (&mut prepared, &host) {
            let mut away = None;
            if let Some(game) = app.take_play() {
                if let Some(trace) = &mut trace {
                    trace.line(format_args!("play {} {}", game.sys, game.title));
                }
                away = Some(game);
            } else {
                // What the menu asked since the last frame goes to the host in the order it was asked
                // (a state saved, then back to the game, is both). One that gives the display back ends
                // the batch: what came after it was meant for a menu that is closed now.
                while let Some(cmd) = app.take_host() {
                    let Some(h) = &mut hosted else { continue };
                    if cmd == solui::model::HostCmd::Save {
                        match h.save() {
                            Some(n) => app.saved(n),
                            None => app.save_failed(),
                        }
                    } else if let solui::model::HostCmd::Disc(n) = cmd {
                        app.disc_changed(n, h.change_disc(n));
                    } else if matches!(
                        cmd,
                        solui::model::HostCmd::Shader(_)
                            | solui::model::HostCmd::Picture(..)
                            | solui::model::HostCmd::Speed(_)
                            | solui::model::HostCmd::Perf(_)
                    ) {
                        h.tell(cmd);
                    } else {
                        away = Some(h.game.clone());
                        h.tell(cmd);
                        while app.take_host().is_some() {}
                        break;
                    }
                }
            }
            if let Some(game) = away {
                if let Some(at) = display.finish()? { stats.flips.push(at); }
                display.release(&gl)?;
                if hosted.is_none() {
                    let players = input.seats().map(|s| s.map_or("", |s| s.id)).join(",");
                    let saves = app.saves_root().unwrap_or_else(|| solui::users::saves(&args.data, 1));
                    let mode = if p720 { "720p" } else { "1080p" };
                    hosted = Hosted::start(host, game.clone(), mode, &players, &args.data, &saves);
                }
                // The TV sleeps and wakes with the console asleep in the game too.
                let tv = [Cec::Standby, Cec::Wake { input: false }].map(|a| solui::screens::tv_ask(&app.state, a));
                let back = hosted.as_mut().map_or(FromHost::Ended(false), |h| h.wait(tv));
                // The UI's clocks did not run in the game: its length is not idle time, nor age for the
                // notification the return puts up.
                last_pass = Instant::now();
                // The host's last picture stays up for its menu; an ended game's went with it.
                if matches!(back, FromHost::Menu(..)) { display.take_over()?; } else { display.take()?; }
                app.reload_handheld();
                input.flush();
                match back {
                    FromHost::Menu(m, system) => {
                        let told = Instant::now();
                        app.menu(&game, m);
                        if system { app.input(input::Action::PowerHold); }
                        app.settle_pictures(&gl, &mut images);
                        changed = true;
                        if let Some(trace) = &mut trace {
                            trace.line(format_args!("menu ready {:.2}", told.elapsed().as_secs_f64() * 1e3));
                        }
                    }
                    FromHost::Ended(ran) => {
                        if let Some(trace) = &mut trace {
                            trace.line(format_args!("back {}", if ran { "ok" } else { "failed" }));
                        }
                        hosted = None;
                        app.played(&game, ran);
                    }
                }
                if let Some(trace) = &mut trace {
                    trace.last_flip = None;
                }
                // Time in the game is not missed refreshes, nor a frame's time.
                last_flip = None;
                stats.flips.clear();
                continue;
            }
        }
        changed = false;
        batch.clear();
        scene::build(&args.scene, &mut prepared, wf, hf, &mut batch);
        let built = begin.elapsed();
        stats.build_sum += built;
        // This frame was built while the GPU drew the one before; that one's
        // flip frees the buffer before it, and then this one is drawn.
        if let Some(flip) = display.finish()? {
            stats.flips.push(flip);
            if let Some(trace) = &mut trace { trace.flip(flip); }
            last_flip = Some(flip);
            // The GPU is done with the atlas: pictures go in now, shown next frame.
            let (arrived, more) = receive(&mut prepared, &gl, &mut images, &mut trace);
            (changed, loading) = (changed | arrived, more);
        }
        let submit = Instant::now();
        batch.draw(&gl);
        // The CPU's part of the frame; the GPU goes on drawing it after.
        let render = built + submit.elapsed();
        if let Some(trace) = &mut trace {
            let screen = match &prepared {
                scene::Prepared::Ui(app) => format!("{:?}", app.state.screen),
                _ => String::from("-"),
            };
            let (cpu, all) = (built.as_secs_f64() * 1e3, render.as_secs_f64() * 1e3);
            let rest = if recent.is_none() { " after-rest" } else { "" };
            trace.line(format_args!("frame cpu {cpu:.2} render {all:.2} {screen}{rest}"));
        }

        if frame == args.shot_frame
            && let Some(path) = &args.shot
        {
            write_ppm(&gl, w.into(), h.into(), path)?;
            println!("wrote {path}");
        }
        if shoot && let Some(asked) = &shot_on {
            let out = format!("{}.ppm", asked.display());
            if let Err(e) = write_ppm(&gl, w.into(), h.into(), &out) {
                eprintln!("solui: {out}: {e}");
            }
            let _ = std::fs::remove_file(asked);
            shoot = false;
        }

        let presented = display.present()?;
        if let Some(at) = presented.at {
            stats.flips.push(at);
            last_flip = Some(at);
            if let Some(trace) = &mut trace { trace.flip(at); }
        }
        if presented.first {
            let up = monotonic().as_secs_f64();
            if let Err(e) = std::fs::write("/dev/kmsg", format!("sol: first frame at {up:.2}s\n")) {
                eprintln!("solui: /dev/kmsg: {e}");
            }
        }

        stats.render_sum += render;
        stats.render_max = stats.render_max.max(render);
        stats.frames += 1;
        stats.counts = batch.counts();
        if continuous && frame % 120 == 119 {
            stats.report();
        }
        frame += 1;
    }
    if let Some(at) = display.finish()? { stats.flips.push(at); }
    Ok(())
}

/// The trace (--trace): each line milliseconds from the start, then what:
/// a press (and the time taking it took), a frame drawn (the CPU's time for
/// it, the screen, whether it ends a rest), a flip (the time since the one
/// before), pictures put in the atlas (the time it took), the memory in use
/// and the files open every two seconds, a game run and the return from it.
struct Trace {
    out: BufWriter<File>,
    start: Instant,
    last_flip: Option<Duration>,
    memory_at: Instant,
}

impl Trace {
    fn create(path: &PathBuf) -> std::io::Result<Trace> {
        let start = Instant::now();
        Ok(Trace { out: BufWriter::new(File::create(path)?), start, last_flip: None, memory_at: start })
    }

    fn line(&mut self, what: std::fmt::Arguments) {
        let _ = writeln!(self.out, "{:.1} {what}", self.start.elapsed().as_secs_f64() * 1e3);
    }

    fn flip(&mut self, at: Duration) {
        match self.last_flip.replace(at) {
            Some(before) => self.line(format_args!("flip {:.1}", (at - before).as_secs_f64() * 1e3)),
            None => self.line(format_args!("flip -")),
        }
    }

    fn memory(&mut self) {
        if self.memory_at.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.memory_at = Instant::now();
        let pages: u64 = std::fs::read_to_string("/proc/self/statm")
            .ok()
            .and_then(|s| s.split_whitespace().nth(1).and_then(|p| p.parse().ok()))
            .unwrap_or(0);
        let files = std::fs::read_dir("/proc/self/fd").map_or(0, |d| d.count());
        self.line(format_args!("memory {} KB files {files}", pages * 4));
        // On the card as it goes, should solui be stopped.
        let _ = self.out.flush();
    }
}

/// Puts the pictures decoded since the last time in the atlas: whether any
/// came, and whether more are on their way. Only while the GPU does not
/// draw from it: the VideoCore's driver copies a whole texture the GPU still
/// reads to change part of it, 16 MB for the atlas.
fn receive(
    prepared: &mut scene::Prepared,
    gl: &glow::Context,
    images: &mut images::Images,
    trace: &mut Option<Trace>,
) -> (bool, bool) {
    let received = Instant::now();
    let (arrived, loading) = scene::receive(prepared, gl, images);
    if arrived && let Some(trace) = trace {
        trace.line(format_args!("pictures {:.2}", received.elapsed().as_secs_f64() * 1e3));
    }
    (arrived, loading)
}

/// Runs a game in the game host, which takes the display (DRM master) and
/// the buttons until it ends; whether it ran and ended well.
/// A game in the game host (host/), while it runs: the process, where the
/// game's menu tells it what to do, where it says the menu has opened, the
/// game, and the CPU's governor from before (the host runs it at its full
/// clock, and sets it back; this does too, should it not have).
struct Hosted {
    child: std::process::Child,
    to: std::process::ChildStdin,
    from: std::io::BufReader<std::process::ChildStdout>,
    game: solui::model::Play,
    governor: Option<String>,
}

/// What the host did, waited for: it opened the game's menu, or the game
/// ended (whether it ran).
enum FromHost {
    Menu(solui::model::GameMenu, bool),
    Ended(bool),
}

const GOVERNOR: &str = "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor";
/// The system daemon: the console's Wi-Fi, cloud, games and TV.
const SOLD: &str = "/usr/bin/sold";

impl Hosted {
    /// Starts the game in the host, which takes the display once it is
    /// given up; its menu is solui's (SOLHOST_MENU); the pads seated as
    /// here (SOLHOST_PLAYERS); the saves of the profile that starts it (SOLHOST_SAVES).
    fn start(host: &Path, game: solui::model::Play, mode: &str, players: &str, data: &Path, saves: &Path) -> Option<Hosted> {
        use std::process::{Command, Stdio};
        let governor = std::fs::read_to_string(GOVERNOR).ok();
        let child = Command::new(host)
            .arg(game.sys)
            .arg(&game.file)
            .env("SOLHOST_MENU", "1")
            .env("SOLHOST_DATA", data)
            .env("SOLHOST_SAVES", saves)
            .env("SOLHOST_BUTTONS", if game.letters { "xbox" } else { "console" })
            .env("SOLHOST_START", game.start.word())
            .env("SOLHOST_SCALE", game.scale)
            .env("SOLHOST_ASPECT", game.aspect)
            .env("SOLHOST_BACKGROUND", game.background)
            .env("SOLHOST_SHADER", game.shader)
            .env("SOLHOST_EDGES", game.edges.to_string())
            .env("SOLHOST_QR", if game.quick_resume { "1" } else { "0" })
            .env("SOLHOST_PAL", if game.pal_60 { "60" } else { "auto" })
            .env("SOLHOST_RUMBLE", if game.rumble { "1" } else { "0" })
            .env("SOLHOST_SLEEP_AFTER", game.sleep_after.map_or(String::new(), |after| after.to_string()))
            .env("SOLHOST_MODE", mode)
            .env("SOLHOST_PLAYERS", players)
            .env("SOLHOST_GAME_PLAYERS", game.players.to_string())
            .env("SOLHOST_PERF", if game.perf { "1" } else { "0" })
            .env("SOLHOST_LANG", if game.english { "en" } else { "pl" })
            .env("SOLHOST_STATES", if game.states { "1" } else { "0" })
            .env("SOLHOST_RA_NOTIFY", if game.ra_notify { "1" } else { "0" })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn();
        let mut child = child.map_err(|e| eprintln!("solui: {}: {e}", host.display())).ok()?;
        let (to, from) = (child.stdin.take()?, child.stdout.take()?);
        Some(Hosted { child, to, from: std::io::BufReader::new(from), game, governor })
    }

    /// Until the host opens the game's menu or ends; the TV told what the
    /// console asleep in the game and awake again tell it.
    fn wait(&mut self, tv: [Option<Cec>; 2]) -> FromHost {
        use std::io::BufRead;
        let mut line = String::new();
        loop {
            line.clear();
            if self.from.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let fields: Vec<&str> = line.trim_end().split('\t').collect();
            if let [kind @ ("menu" | "system-menu"), frame, w, h, dir, played, ref extra @ ..] = fields[..] {
                let discs = match extra {
                    [n, count] => n.parse::<usize>().ok().zip(count.parse::<usize>().ok())
                        .filter(|&(n, count)| count > 1 && (1..=count).contains(&n)),
                    _ => None,
                };
                let menu = solui::model::GameMenu {
                    frame: PathBuf::from(frame),
                    size: (w.parse().unwrap_or(0), h.parse().unwrap_or(0)),
                    dir: PathBuf::from(dir),
                    played: played.parse().unwrap_or(0),
                    discs,
                };
                return FromHost::Menu(menu, kind == "system-menu");
            }
            let told = match fields[..] {
                ["asleep"] => tv[0],
                ["awake"] => tv[1],
                _ => None,
            };
            if let Some(ask) = told {
                match std::process::Command::new(SOLD).args(solui::net::cec_args(ask)).spawn() {
                    Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
                    Err(e) => eprintln!("solui: {SOLD}: {e}"),
                }
            }
            // Asleep in the game: the pads let go of, as asleep in the UI.
            if fields[..] == ["asleep"] {
                solui::screens::pads_off(std::path::Path::new(SOLD));
            }
            eprintln!("solui: the game host said {:?}", line.trim_end());
        }
        let ran = self.child.wait().is_ok_and(|status| status.success());
        if let Some(governor) = &self.governor {
            let _ = std::fs::write(GOVERNOR, governor.trim());
        }
        FromHost::Ended(ran)
    }

    fn tell(&mut self, cmd: solui::model::HostCmd) {
        use std::io::Write;
        if let Err(e) = writeln!(self.to, "{}", cmd.line()) {
            eprintln!("solui: the game host: {e}");
        }
    }

    /// The players seated anew from the menu (Ustaw graczy): their pads by
    /// id, the first player's first; the menu stays open.
    fn players(&mut self, ids: &[String]) {
        use std::io::Write;
        if let Err(e) = writeln!(self.to, "players\t{}", ids.join("\t")) {
            eprintln!("solui: the game host: {e}");
        }
    }

    /// A state of the game saved, with the menu open: its number.
    fn save(&mut self) -> Option<u32> {
        use std::io::BufRead;
        self.tell(solui::model::HostCmd::Save);
        let mut line = String::new();
        self.from.read_line(&mut line).ok()?;
        line.trim_end().strip_prefix("saved\t")?.parse().ok()
    }

    fn change_disc(&mut self, n: usize) -> bool {
        use std::io::BufRead;
        let cmd = solui::model::HostCmd::Disc(n);
        self.tell(cmd);
        let mut line = String::new();
        self.from.read_line(&mut line).is_ok() && line.trim_end() == cmd.line()
    }
}

/// Draws the scene off screen after the --do actions and writes it to --shot.
fn headless(args: &Args) -> Result<(), Box<dyn Error>> {
    let path = args.shot.as_deref().ok_or("--headless needs --shot")?;
    // As large as the view: 1920 x 1080, or a handheld's (SOLUI_DEVICE=tsp).
    let (w, h) = solui::ui::view();
    let (w, h) = (w as u32, h as u32);
    let egl = gl::Egl::surfaceless()?;
    let gl = egl.glow();
    unsafe {
        let texture = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA as i32,
            w as i32,
            h as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        let fbo = gl.create_framebuffer()?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
        if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
            return Err("off-screen framebuffer incomplete".into());
        }
        gl.viewport(0, 0, w as i32, h as i32);
    }
    let (wf, hf) = (w as f32, h as f32);
    let mut batch = batch::Batch::new(&gl, wf, hf)?;
    let mut images = images::Images::new(&gl, args.rgb565, !args.linear)?;
    let mut prepared = scene::prepare(&args.scene, &gl, &mut images, &args.assets, w / args.zoom, h / args.zoom);
    // A handheld's own screens (SOLUI_DEVICE=tsp), its hardware simulated.
    if let scene::Prepared::Ui(app) = &mut prepared {
        app.use_device(&solui::device::Device::this());
    }
    // The profiles of a data directory, when one is given (the comparisons never do).
    if let (Some(dir), scene::Prepared::Ui(app)) = (&args.profiles, &mut prepared) {
        app.use_profiles(dir);
    }
    // The mockup's games, unless a games folder is given (as the comparisons never do).
    if let (Some(dir), scene::Prepared::Ui(app)) = (&args.games, &mut prepared) {
        app.use_games(dir);
    }
    // As the mockup's shots: nothing moves on by itself.
    if let scene::Prepared::Ui(app) = &mut prepared {
        app.timers = false;
    }

    // Every picture in, then each action and the motion after it, at 60 fps.
    let dt = 1.0 / 60.0;
    let settle = |prepared: &mut scene::Prepared| {
        for _ in 0..600 {
            if !scene::step(prepared, dt) {
                break;
            }
        }
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while scene::receive(&mut prepared, &gl, &mut images).1 {
        if Instant::now() > deadline {
            return Err("pictures still loading after 10 s".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    settle(&mut prepared);
    for step in &args.actions {
        match step {
            Step::Press(action) => scene::input(&mut prepared, *action),
            Step::Event(name) => scene::event(&mut prepared, name),
        };
        settle(&mut prepared);
    }
    // And the pictures the screens the buttons led to asked for.
    while scene::receive(&mut prepared, &gl, &mut images).1 {
        if Instant::now() > deadline {
            return Err("pictures still loading after 10 s".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    settle(&mut prepared);

    batch.clear();
    scene::build(&args.scene, &mut prepared, wf, hf, &mut batch);
    batch.draw(&gl);
    unsafe { gl.finish() };
    write_ppm(&gl, w, h, path)?;
    if let (Some(dump), scene::Prepared::Ui(app)) = (&args.dump, &prepared) {
        std::fs::write(dump, app.dump())?;
    }
    if args.layers {
        print!("{}", batch.report());
    }
    if args.repeat > 0 {
        let begin = Instant::now();
        for _ in 0..args.repeat {
            batch.clear();
            scene::build(&args.scene, &mut prepared, wf, hf, &mut batch);
        }
        println!("build avg {:.1} µs", begin.elapsed().as_secs_f64() * 1e6 / args.repeat as f64);
    }
    let (quads, draws) = batch.counts();
    println!("wrote {path}: quads {quads}  draws {draws}");
    Ok(())
}

/// The frame just drawn, as a binary PPM (GL's rows go bottom up).
/// The settings' file on the card (store.rs), empty without one.
fn read_settings(data: &Path) -> String {
    std::fs::read_to_string(data.join("settings")).unwrap_or_default()
}

fn write_ppm(gl: &glow::Context, w: u32, h: u32, path: &str) -> std::io::Result<()> {
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    unsafe {
        gl.read_pixels(
            0,
            0,
            w as i32,
            h as i32,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut pixels)),
        );
    }
    let mut out = BufWriter::new(File::create(path)?);
    write!(out, "P6\n{w} {h}\n255\n")?;
    for row in pixels.chunks_exact((w * 4) as usize).rev() {
        for px in row.chunks_exact(4) {
            out.write_all(&px[..3])?;
        }
    }
    out.flush()
}
