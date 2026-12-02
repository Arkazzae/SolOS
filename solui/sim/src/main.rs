//! Sol OS's UI in a window on a PC: the console's screens and its GLES 2
//! drawing (solui), in an SDL window with a GLES 2 context, at 60 fps. The
//! keyboard works as in the mockup (arrows, Enter A, Esc B, Q and E the
//! bumpers, 1 and 3 the triggers, X, Y, M Menu, V View, H the Xbox
//! button; H with Q, the Xbox button with LB, a quick save), and so does a pad: SDL's game controllers, an Xbox pad over USB
//! or Bluetooth among them, with the left stick as the d-pad and held
//! directions repeating as on the console.
//!
//!   solsim [ui] [--first] [--device BOARD] [--assets DIR] [--scale K] [--shot FILE.ppm]
//!
//! --device tsp runs it as the TrimUI Smart Pro (docs/ui.md), its hardware simulated: its own
//! settings and first run, its view (1600 x 900 in a 1280 x 720 window at the default scale), and
//! its keys: + and - the volume, with Shift the brightness (Menu held and a volume key on the
//! handheld), P the power button (held 1.2 s, its menu), J headphones in or out of its jack;
//! Shift+F1 a low battery (again, an empty one), Shift+F11 the
//! charger in or out.
//!
//! Game pictures come from SOLSIM_ART, a directory with the mockup's
//! layout (libretro/boxart and libretro/snap from libretro-thumbnails,
//! platforms, console-logos, illo, shots), linked into an assets directory
//! solui reads. Without it the menu shows placeholders; solui's own
//! console marks always show. --scale sizes
//! the window (0.5 by default: 960 x 540); the UI is always laid out at
//! 1920 x 1080. F12 prints the buttons pressed so far, so a state can be
//! replayed headless and compared with the mockup's frame by frame.
//!
//! --first starts as a console turned on for the first time: the boot, then
//! pairing. The function keys are the hardware events of the mockup's side
//! panel: F1 a pad in pairing mode, F2 pairing failed, F3 a minute without
//! a pad, F4 ten minutes (the screen dims), F5 the USB cable in, F6 the
//! drive ejected, F7 the SD card back with power, F8 a power cut, F9 a cold
//! start with no pad, F10 the pad gone, F11 the pad back; with Shift, F1
//! the pad's battery low, F2 Wi-Fi on for the covers, F3 leaving a game
//! (the saves sent), F4 another save of the game in the cloud (on its page),
//! F5 an achievement unlocked, F6 a phone opening the web panel, F7 three
//! games uploaded through it, F8 the Google account linked, F9 logged in to
//! RetroAchievements, F10 the USB cable pulled out without ejecting the
//! drive. H or the Xbox button held 700 ms is sleep. --shot
//! writes the window's frame once everything has arrived and stopped, and
//! quits: a check that the window draws what solui --headless does.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use glow::HasContext;
use sdl2::controller::{Axis, Button, GameController};
use sdl2::event::Event;
use sdl2::keyboard::Keycode;
use sdl2::video::{GLProfile, SwapInterval};
use solui::batch::Batch;
use solui::images::Images;
use solui::input::Action;
use solui::scene::{self, Scene};

/// A held direction repeats after this, then at this pace, as on the console.
const REPEAT_DELAY: Duration = Duration::from_millis(400);
const REPEAT_EVERY: Duration = Duration::from_millis(110);
/// The stick: a direction past 60% of its travel, let go under 35%.
const STICK_PRESS: f32 = 0.6;
const STICK_RELEASE: f32 = 0.35;
/// The Xbox button held this long is sleep, not the overlay; the handheld's power button, its menu.
const GUIDE_HOLD: Duration = Duration::from_millis(700);
const POWER_HOLD: Duration = Duration::from_millis(1200);

fn main() -> Result<(), String> {
    let mut scene = Scene::Ui(Vec::new());
    let mut assets = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/target/assets"));
    let mut scale = 0.5f32;
    let mut shot: Option<String> = None;
    let mut explicit = false;
    let mut device = solui::device::Device::of_board("", false);
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "ui" => scene = Scene::Ui(Vec::new()),
            "--first" => scene = Scene::Ui(vec![("scenario".into(), "first".into())]),
            "--assets" => {
                assets = PathBuf::from(it.next().ok_or("missing directory")?);
                explicit = true;
            }
            "--scale" => scale = it.next().and_then(|s| s.parse().ok()).ok_or("missing scale")?,
            "--device" => device = solui::device::Device::of_board(&it.next().ok_or("missing board")?, true),
            "--shot" => shot = Some(it.next().ok_or("missing file")?),
            _ => {
                return Err(format!(
                    "unknown argument {arg}\nusage: solsim [ui] [--first] [--device BOARD] [--assets DIR] [--scale K] [--shot FILE.ppm]"
                ));
            }
        }
    }
    if !explicit {
        link_pictures(&assets);
    }

    let sdl = sdl2::init()?;
    let video = sdl.video()?;
    let attr = video.gl_attr();
    attr.set_context_profile(GLProfile::GLES);
    attr.set_context_version(2, 0);
    // The UI's view, and the window: half the TV's 1080p by default, or the handheld's own screen.
    solui::ui::set_view(device.view());
    let (vw, vh) = solui::ui::view();
    let screen = if device.handheld() { (2560.0, 1440.0) } else { (1920.0, 1080.0) };
    let (w, h) = ((screen.0 * scale) as u32, (screen.1 * scale) as u32);
    let window =
        video.window("Sol", w, h).opengl().resizable().position_centered().build().map_err(|e| e.to_string())?;
    let _context = window.gl_create_context()?;
    video.gl_set_swap_interval(SwapInterval::VSync)?;
    let gl = unsafe { glow::Context::from_loader_function(|name| video.gl_get_proc_address(name).cast()) };

    let mut batch = Batch::new(&gl, vw, vh)?;
    let mut images = Images::new(&gl, false, true)?;
    let mut prepared = scene::prepare(&scene, &gl, &mut images, &assets, vw as u32, vh as u32);
    if let scene::Prepared::Ui(app) = &mut prepared {
        app.use_device(&device);
    }
    let handheld = device.handheld();
    let controllers = sdl.game_controller()?;
    let mut pads: Vec<GameController> = Vec::new();
    let mut events = sdl.event_pump()?;

    let mut pressed: Vec<&'static str> = Vec::new();
    let mut held: Option<(Action, Instant)> = None;
    let mut guide: Option<Instant> = None;
    // The Xbox button and LB held (H and Q, or the pad's), for the quick save they make together.
    let (mut guide_down, mut lb_down) = (false, false);
    let mut power: Option<Instant> = None;
    let mut jack = false;
    let mut stick = [0i8; 2];
    let mut last = Instant::now();
    loop {
        let mut actions = Vec::new();
        for event in events.poll_iter() {
            match event {
                Event::Quit { .. } => return Ok(()),
                Event::KeyDown { keycode: Some(Keycode::F12), repeat: false, .. } => {
                    let keys = pressed.join(",");
                    println!("solsim: pressed {}", if keys.is_empty() { "nothing" } else { &keys });
                    println!("  replay it headless: solui --headless ui --do '{keys}'");
                }
                Event::KeyDown { keycode: Some(key), repeat: false, keymod, .. } if hardware(key, keymod).is_some() => {
                    let name = hardware(key, keymod).unwrap();
                    if !scene::event(&mut prepared, name) {
                        println!("solsim: {name}: not on this screen");
                    }
                }
                // The Xbox button: pressed on its release, unless it was held or made a quick save.
                Event::KeyDown { keycode: Some(Keycode::H), repeat: false, .. } => {
                    guide_down = true;
                    guide = quick_save(lb_down, &mut actions);
                }
                Event::KeyUp { keycode: Some(Keycode::H), .. } => {
                    guide_down = false;
                    if guide.take().is_some() {
                        actions.push(Action::Guide);
                    }
                }
                // LB: with the Xbox button held, a quick save instead (as the console's input.rs).
                Event::KeyDown { keycode: Some(Keycode::Q), repeat: false, .. } => {
                    lb_down = true;
                    lb(guide_down, &mut guide, &mut actions);
                }
                Event::KeyUp { keycode: Some(Keycode::Q), .. } => lb_down = false,
                // The handheld's power button, the same: pressed on its release, unless held.
                Event::KeyDown { keycode: Some(Keycode::P), repeat: false, .. } if handheld => power = Some(Instant::now()),
                Event::KeyUp { keycode: Some(Keycode::P), .. } if handheld => {
                    if power.take().is_some() {
                        actions.push(Action::Power);
                    }
                }
                // Its headphone jack: J plugs them in or pulls them out.
                Event::KeyDown { keycode: Some(Keycode::J), repeat: false, .. } if handheld => {
                    jack = !jack;
                    actions.push(if jack { Action::JackIn } else { Action::JackOut });
                }
                // Its volume keys, repeating as held; with Shift the brightness.
                Event::KeyDown { keycode: Some(key), keymod, .. } if handheld && volume_key(key, keymod).is_some() => {
                    actions.extend(volume_key(key, keymod));
                }
                Event::ControllerButtonDown { button: Button::Guide, .. } => {
                    guide_down = true;
                    guide = quick_save(lb_down, &mut actions);
                }
                Event::ControllerButtonUp { button: Button::Guide, .. } => {
                    guide_down = false;
                    if guide.take().is_some() {
                        actions.push(Action::Guide);
                    }
                }
                Event::ControllerButtonDown { button: Button::LeftShoulder, .. } => {
                    lb_down = true;
                    lb(guide_down, &mut guide, &mut actions);
                }
                Event::ControllerButtonUp { button: Button::LeftShoulder, .. } => lb_down = false,
                Event::KeyDown { keycode: Some(key), repeat, .. } => {
                    if let Some(a) = key_action(key)
                        && (!repeat || is_direction(a))
                    {
                        actions.push(a);
                    }
                }
                Event::ControllerDeviceAdded { which, .. } => match controllers.open(which) {
                    Ok(pad) => {
                        println!("solsim: pad {}", pad.name());
                        pads.push(pad);
                    }
                    Err(e) => eprintln!("solsim: pad {which}: {e}"),
                },
                Event::ControllerButtonDown { button, .. } => {
                    if let Some(a) = button_action(button) {
                        actions.push(a);
                        if is_direction(a) {
                            held = Some((a, Instant::now() + REPEAT_DELAY));
                        }
                    }
                }
                Event::ControllerButtonUp { button, .. } => {
                    if held.is_some_and(|(a, _)| Some(a) == button_action(button)) {
                        held = None;
                    }
                }
                Event::ControllerAxisMotion { axis: axis @ (Axis::LeftX | Axis::LeftY), value, .. } => {
                    let i = usize::from(axis == Axis::LeftY);
                    let at = f32::from(value) / 32767.0;
                    let now = match stick[i] {
                        0 if at.abs() > STICK_PRESS => at.signum() as i8,
                        p if p != 0 && at * f32::from(p) < STICK_RELEASE => 0,
                        p => p,
                    };
                    if now != stick[i] {
                        let direction = |p: i8| match (i, p) {
                            (0, -1) => Action::Left,
                            (0, _) => Action::Right,
                            (_, -1) => Action::Up,
                            _ => Action::Down,
                        };
                        if now != 0 {
                            actions.push(direction(now));
                            held = Some((direction(now), Instant::now() + REPEAT_DELAY));
                        } else if held.is_some_and(|(a, _)| a == direction(stick[i])) {
                            held = None;
                        }
                        stick[i] = now;
                    }
                }
                _ => {}
            }
        }
        if guide.is_some_and(|at| at.elapsed() >= GUIDE_HOLD) {
            guide = None;
            actions.push(Action::GuideHold);
        }
        if power.is_some_and(|at| at.elapsed() >= POWER_HOLD) {
            power = None;
            actions.push(Action::PowerHold);
        }
        if let Some((a, at)) = held
            && Instant::now() >= at
        {
            actions.push(a);
            held = Some((a, at + REPEAT_EVERY));
        }
        for a in actions {
            if scene::input(&mut prepared, a) {
                pressed.push(action_name(a));
            }
        }

        let (_, loading) = scene::receive(&mut prepared, &gl, &mut images);
        let now = Instant::now();
        let dt = (now - last).as_secs_f32().min(0.1);
        last = now;
        scene::passed(&mut prepared, dt);
        let moving = scene::step(&mut prepared, dt);
        batch.clear();
        scene::build(&scene, &mut prepared, vw, vh, &mut batch);
        let (dw, dh) = window.drawable_size();
        unsafe {
            gl.viewport(0, 0, dw as i32, dh as i32);
        }
        batch.draw(&gl);
        if let Some(path) = &shot
            && !loading
            && !moving
        {
            write_ppm(&gl, dw, dh, path).map_err(|e| format!("{path}: {e}"))?;
            println!("solsim: wrote {path}");
            return Ok(());
        }
        window.gl_swap_window();
    }
}

/// The frame drawn, as a binary PPM (GL's rows go bottom up).
fn write_ppm(gl: &glow::Context, w: u32, h: u32, path: &str) -> std::io::Result<()> {
    use std::io::Write;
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
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    write!(out, "P6\n{w} {h}\n255\n")?;
    for row in pixels.chunks_exact((w * 4) as usize).rev() {
        for px in row.chunks_exact(4) {
            out.write_all(&px[..3])?;
        }
    }
    out.flush()
}

/// The assets directory solui reads, made of links to the game art SOLSIM_ART
/// points at, and to solui's own console marks.
fn link_pictures(assets: &std::path::Path) {
    let art = std::env::var_os("SOLSIM_ART").map(PathBuf::from).unwrap_or_default();
    let marks = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../marks"));
    let _ = std::fs::create_dir_all(assets);
    let links = [("snap", "libretro/snap"), ("boxart", "libretro/boxart"), ("platforms", "platforms"), ("console-logos", "console-logos"), ("illo", ""), ("shots", "shots")];
    for (link, target) in links {
        if assets.join(link).exists() {
            continue;
        }
        if let Err(e) = std::os::unix::fs::symlink(art.join(target), assets.join(link)) {
            eprintln!("solsim: {}: {e}", assets.join(link).display());
        }
    }
    if !assets.join("console-marks").exists() {
        if let Err(e) = std::os::unix::fs::symlink(&marks, assets.join("console-marks")) {
            eprintln!("solsim: {}: {e}", assets.join("console-marks").display());
        }
    }
    if !art.join("libretro").is_dir() {
        eprintln!("solsim: no game art; set SOLSIM_ART to a directory holding boxart/ and snap/ from libretro-thumbnails");
    }
    if !art.join("shots").is_dir() {
        eprintln!("solsim: no stand-in game frames in SOLSIM_ART/shots");
    }
}

/// The function keys: the mockup's hardware events, by its names.
fn hardware(key: Keycode, keymod: sdl2::keyboard::Mod) -> Option<&'static str> {
    let shift = keymod.intersects(sdl2::keyboard::Mod::LSHIFTMOD | sdl2::keyboard::Mod::RSHIFTMOD);
    Some(match key {
        Keycode::F1 if shift => "low-battery",
        Keycode::F2 if shift => "wifi-on",
        Keycode::F3 if shift => "cloud-sync",
        Keycode::F4 if shift => "save-conflict",
        Keycode::F5 if shift => "ra-unlock",
        Keycode::F6 if shift => "panel-client",
        Keycode::F7 if shift => "panel-upload",
        Keycode::F8 if shift => "cloud-linked",
        Keycode::F9 if shift => "ra-logged",
        Keycode::F10 if shift => "usb-yank",
        Keycode::F11 if shift => "charger",
        Keycode::F1 => "pad-pairing",
        Keycode::F2 => "pair-fail",
        Keycode::F3 => "pair-minute",
        Keycode::F4 => "pair-10min",
        Keycode::F5 => "usb-in",
        Keycode::F6 => "usb-eject",
        Keycode::F7 => "sd-back",
        Keycode::F8 => "power-cut",
        Keycode::F9 => "cold-no-pad",
        Keycode::F10 => "pad-off",
        Keycode::F11 => "pad-back",
        _ => return None,
    })
}

/// The handheld's volume keys: + and -, with Shift its brightness.
fn volume_key(key: Keycode, keymod: sdl2::keyboard::Mod) -> Option<Action> {
    let shift = keymod.intersects(sdl2::keyboard::Mod::LSHIFTMOD | sdl2::keyboard::Mod::RSHIFTMOD);
    Some(match key {
        Keycode::EQUALS | Keycode::PLUS | Keycode::KP_PLUS if shift => Action::BrightnessUp,
        Keycode::MINUS | Keycode::KP_MINUS if shift => Action::BrightnessDown,
        Keycode::EQUALS | Keycode::PLUS | Keycode::KP_PLUS => Action::VolumeUp,
        Keycode::MINUS | Keycode::KP_MINUS => Action::VolumeDown,
        _ => return None,
    })
}

fn is_direction(a: Action) -> bool {
    matches!(a, Action::Left | Action::Right | Action::Up | Action::Down)
}

/// The Xbox button pressed: with LB held, a quick save, after which its release opens no menu
/// and holding it is no sleep (None); else the moment it went down, for its press or hold.
fn quick_save(lb_down: bool, actions: &mut Vec<Action>) -> Option<Instant> {
    if lb_down {
        actions.push(Action::QuickSave);
        return None;
    }
    Some(Instant::now())
}

/// LB pressed: with the Xbox button held, a quick save, no press of LB, and the Xbox button then
/// neither a menu as it goes nor sleep; else LB.
fn lb(guide_down: bool, guide: &mut Option<Instant>, actions: &mut Vec<Action>) {
    if guide_down {
        *guide = None;
        actions.push(Action::QuickSave);
    } else {
        actions.push(Action::PrevTab);
    }
}

/// The mockup's keys (KEYS in makieta.js).
fn key_action(key: Keycode) -> Option<Action> {
    Some(match key {
        Keycode::LEFT => Action::Left,
        Keycode::RIGHT => Action::Right,
        Keycode::UP => Action::Up,
        Keycode::DOWN => Action::Down,
        Keycode::RETURN | Keycode::SPACE => Action::Accept,
        Keycode::ESCAPE | Keycode::BACKSPACE => Action::Back,
        Keycode::Q => Action::PrevTab,
        Keycode::E => Action::NextTab,
        Keycode::X => Action::X,
        Keycode::Y => Action::Y,
        Keycode::NUM_1 | Keycode::PAGEUP => Action::PrevPage,
        Keycode::NUM_3 | Keycode::PAGEDOWN => Action::NextPage,
        Keycode::M => Action::Menu,
        Keycode::V => Action::View,
        _ => return None,
    })
}

/// An Xbox pad, as SDL names its buttons.
fn button_action(button: Button) -> Option<Action> {
    Some(match button {
        Button::DPadLeft => Action::Left,
        Button::DPadRight => Action::Right,
        Button::DPadUp => Action::Up,
        Button::DPadDown => Action::Down,
        Button::A => Action::Accept,
        Button::B => Action::Back,
        Button::X => Action::X,
        Button::Y => Action::Y,
        Button::LeftShoulder => Action::PrevTab,
        Button::RightShoulder => Action::NextTab,
        Button::Start => Action::Menu,
        Button::Back => Action::View,
        _ => return None,
    })
}

/// The name the mockup and solui --do give a button.
fn action_name(a: Action) -> &'static str {
    match a {
        Action::Left => "left",
        Action::Right => "right",
        Action::Up => "up",
        Action::Down => "down",
        Action::Accept => "a",
        Action::Back => "b",
        Action::PrevTab => "lb",
        Action::NextTab => "rb",
        Action::X => "x",
        Action::Y => "y",
        Action::PrevPage => "lt",
        Action::NextPage => "rt",
        Action::Menu => "menu",
        Action::View => "view",
        Action::Guide => "guide",
        Action::GuideHold => "guide-hold",
        Action::VolumeUp => "vol+",
        Action::VolumeDown => "vol-",
        Action::Power => "power",
        Action::PowerHold => "power-hold",
        Action::BrightnessUp => "bright+",
        Action::BrightnessDown => "bright-",
        Action::JackIn => "jack-in",
        Action::JackOut => "jack-out",
        Action::QuickSave => "quick-save",
    }
}
