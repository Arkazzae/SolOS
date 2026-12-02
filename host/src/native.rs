//! Native games: a program of its own that draws and plays by itself (Horizon, Minecraft in Rust), not a
//! core the host runs. The host gives it the console's display (the game opens its own surface on it, so
//! solhost opens none), speaks to it over the game's control socket, and carries the pad across: the
//! buttons and sticks Sol read, as `pad` lines (pad.rs). Held Xbox button leaves the game, as it leaves a
//! core's. See docs/host.md.
//!
//! The game's folder is the one argument (`solhost horizon DIR`): DIR/resources the game's prepared data.
//! Its own files (worlds, options, logs) go to the saves tree, the current profile's
//! (/data/users/<id>/saves/horizon/NAME, saves.rs), as a console game's do. SOLHOST_HORIZON names another
//! program than /usr/bin/horizon-client, SOLHOST_NATIVE_SOCKET the control socket
//! (/run/horizon-control.sock), SOLHOST_NATIVE_DISTANCE the render distance in chunks (2),
//! SOLHOST_NATIVE_SIZE the picture's WxH (1280x720) and SOLHOST_NATIVE_ATLAS the GPU's largest texture
//! side (4096).

mod pad;

use std::error::Error;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use solui::input::{Action, Input};

use crate::saves::Saves;
use pad::Pad;

/// The systems that are native games and not cores.
pub const SYSTEMS: [&str; 1] = ["horizon"];

pub fn is_native(sys: &str) -> bool {
    SYSTEMS.contains(&sys)
}

/// Sol's buttons for the game's, in the order of `pad::NAMES`. The Xbox layout both sides: A is south.
/// (The sticks' clicks are not Sol buttons yet: sprinting is not on the pad until they are.)
const BUTTONS: [(Action, &str); 14] = [
    (Action::Accept, "south"),
    (Action::Back, "east"),
    (Action::X, "west"),
    (Action::Y, "north"),
    (Action::PrevTab, "lb"),
    (Action::NextTab, "rb"),
    (Action::PrevPage, "lt"),
    (Action::NextPage, "rt"),
    (Action::View, "select"),
    (Action::Menu, "start"),
    (Action::Up, "up"),
    (Action::Down, "down"),
    (Action::Left, "left"),
    (Action::Right, "right"),
];

/// The first player's pad, as the game takes it. The d-pad is the pad's own buttons; a stick is a stick.
fn read(input: &Input) -> Pad {
    let held = input.player_buttons()[0];
    let buttons = BUTTONS.iter().enumerate().fold(0, |b, (i, (action, _))| if held & action.bit() != 0 { b | 1 << i } else { b });
    Pad::new(buttons, input.sticks()[0], input.right_sticks()[0])
}

/// The game's settings files on a first start, and what is in them (`Setup::first_settings`): block textures at 32 px,
/// the size of all but one, for the memory (at 64 px it runs out). The picture is otherwise the game's own.
const FIRST_SETTINGS: [(&str, &str); 1] = [("horizon-graphics.txt", "textureBudgetMiB:8\n")];

/// How the game is run.
struct Setup {
    program: PathBuf,
    resources: PathBuf,
    /// The game's folder for worlds, options and logs.
    files: PathBuf,
    socket: PathBuf,
    distance: u32,
    size: (u32, u32),
    /// The largest texture side the display's GPU allows.
    atlas: u32,
}

impl Setup {
    fn new(game: &Path, files: &Path) -> Result<Setup, Box<dyn Error>> {
        let var = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
        let resources = game.join("resources");
        if !resources.is_dir() {
            return Err(format!("{}: no prepared resources (horizon-prepare)", resources.display()).into());
        }
        let size = var("SOLHOST_NATIVE_SIZE")
            .and_then(|s| {
                let (w, h) = s.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?))
            })
            .unwrap_or((1280, 720));
        Ok(Setup {
            program: var("SOLHOST_HORIZON").map_or_else(|| "/usr/bin/horizon-client".into(), PathBuf::from),
            resources,
            files: files.to_owned(),
            socket: var("SOLHOST_NATIVE_SOCKET").map_or_else(|| "/run/horizon-control.sock".into(), PathBuf::from),
            distance: var("SOLHOST_NATIVE_DISTANCE").and_then(|d| d.parse().ok()).unwrap_or(3),
            size,
            atlas: var("SOLHOST_NATIVE_ATLAS").and_then(|d| d.parse().ok()).unwrap_or(4096),
        })
    }

    /// What a first start needs to fit a 1 GB handheld, measured on the TrimUI Smart Pro: block textures at 32 px
    /// (one 64 px texture otherwise sets the size of all of them, and the game runs out of memory before its first
    /// frame). Once the file is there it is the player's.
    fn first_settings(&self) -> std::io::Result<()> {
        for (name, text) in FIRST_SETTINGS {
            let path = self.files.join(name);
            if !path.exists() {
                std::fs::write(path, text)?;
            }
        }
        Ok(())
    }

    fn spawn(&self) -> std::io::Result<Child> {
        // A socket left by a game that did not end well would be connected to before the new one binds.
        let _ = std::fs::remove_file(&self.socket);
        std::fs::create_dir_all(&self.files)?;
        self.first_settings()?;
        Command::new(&self.program)
            .arg("--display")
            .arg("--control-socket")
            .arg(&self.socket)
            .arg("--resources")
            .arg(&self.resources)
            .arg("--game-dir")
            .arg(&self.files)
            .arg("--home")
            .arg(self.files.join("home"))
            .arg("--render-distance")
            .arg(self.distance.to_string())
            // The handheld's GPU allows 4096 texels a side: the GUI atlas is made compact for it.
            .arg("--atlas-limit")
            .arg(self.atlas.to_string())
            .arg("--width")
            .arg(self.size.0.to_string())
            .arg("--height")
            .arg(self.size.1.to_string())
            // Two malloc arenas rather than a dozen (a thread each): the game's threads' scratch is
            // given back, 110 MB less at the peak on a PC.
            .env("MALLOC_ARENA_MAX", "2")
            // The game's exact terrain shaders: its own picture for two thirds of the GPU's time on the handheld.
            .env("HORIZON_LEAN", "2")
            // The game keeps its snapshot of the loaded tables in `.horizon-cache` in its working directory.
            .current_dir(&self.files)
            .env("HORIZON_HOME", self.files.join("home"))
            .stdin(Stdio::null())
            .spawn()
    }
}

/// How long a line for the game may wait for room in its socket. The pad's lines are few, and the socket
/// holds thousands of them: one that waits this long means the game has stopped reading.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// The game's control socket, once it has bound it: the game loads for many seconds first.
fn connect(setup: &Setup, child: &mut Child, stop: &AtomicBool) -> Result<UnixStream, Box<dyn Error>> {
    let started = Instant::now();
    loop {
        if let Ok(stream) = UnixStream::connect(&setup.socket) {
            stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
            return Ok(stream);
        }
        if let Some(status) = child.try_wait()? {
            return Err(format!("the game ended before it listened: {status}").into());
        }
        if stop.load(Ordering::Relaxed) {
            return Err("left before the game listened".into());
        }
        if started.elapsed() > Duration::from_secs(300) {
            return Err("the game did not listen in five minutes".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Runs the game until it ends or the players leave it; the host's exit code is whether it ran well.
pub fn run(sys: &str, game: &Path) -> Result<(), Box<dyn Error>> {
    let mut saves = Saves::of(sys, game);
    let setup = Setup::new(game, &saves.dir().join("files"))?;
    let mut child = setup.spawn().map_err(|e| format!("{}: {e}", setup.program.display()))?;
    crate::say(&format!("{sys} {} (pid {})", game.display(), child.id()));
    saves.run();

    // Solui, which waits, is the one that tells the game to stop: its closing the pipe, or a quit. Without
    // it (a test from a shell) nothing does but the pad.
    let stop = Arc::new(AtomicBool::new(false));
    if std::env::var_os("SOLHOST_MENU").is_some() {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut line = String::new();
            let mut stdin = std::io::stdin().lock();
            while stdin.read_line(&mut line).unwrap_or(0) > 0 {
                if line.trim_end() == "quit" {
                    break;
                }
                line.clear();
            }
            stop.store(true, Ordering::Relaxed);
        });
    }

    let mut input = Input::open();
    input.seat(&std::env::var("SOLHOST_PLAYERS").unwrap_or_default().split(',').map(String::from).collect::<Vec<_>>());
    input.keep();

    let result = play(&setup, &mut child, &mut input, &stop);

    // However it ended, the game is not left running behind a host that has gone.
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = std::fs::remove_file(&setup.socket);
    saves.end_session();
    saves.keep_time(saves.played());
    result
}

fn play(setup: &Setup, child: &mut Child, input: &mut Input, stop: &AtomicBool) -> Result<(), Box<dyn Error>> {
    let socket = connect(setup, child, stop)?;
    crate::say("the game listens");
    // The replies are one JSON line each; they matter only when a command failed.
    let replies = BufReader::new(socket.try_clone()?);
    std::thread::spawn(move || {
        for line in replies.lines().map_while(Result::ok) {
            if line.contains("\"error\"") {
                crate::say(&format!("the game said {line}"));
            }
        }
    });
    talk(socket, child, input, stop)
}

/// One line for the game. A game that has stopped reading its socket fills it, and a write then waits for ever
/// but for the socket's write timeout: the game counts as gone, and the caller ends it.
fn send(socket: &mut UnixStream, line: &str) -> Result<(), String> {
    socket.write_all(format!("{line}\n").as_bytes()).map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => "the game does not read its socket".to_owned(),
        _ => format!("the game's socket: {e}"),
    })
}

/// The pad's lines for the game until it ends or the players leave it.
fn talk(mut socket: UnixStream, child: &mut Child, input: &mut Input, stop: &AtomicBool) -> Result<(), Box<dyn Error>> {
    let mut sent = Pad::default();
    let mut leaving = None::<Instant>;
    loop {
        if let Some(status) = child.try_wait()? {
            // Asked to leave, it has: however it ended. Otherwise a game that stopped on its own is a failure.
            return if status.success() || leaving.is_some() { Ok(()) } else { Err(format!("the game ended: {status}").into()) };
        }
        // Held Xbox button, as in a core's game: leave. The game gets a quit; it saves, then ends.
        let left = input.wait(Some(Duration::from_millis(8))).contains(&Action::GuideHold);
        if (left || stop.load(Ordering::Relaxed)) && leaving.is_none() {
            leaving = Some(Instant::now());
            send(&mut socket, pad::release())?;
            send(&mut socket, "quit")?;
            crate::say("quit sent");
        }
        if let Some(at) = leaving {
            // A game that does not end in a minute has its world saved, or is not going to.
            if at.elapsed() > Duration::from_secs(60) {
                return Err("the game did not end after a quit".into());
            }
            continue;
        }
        let next = read(input);
        for line in pad::lines(&sent, &next) {
            send(&mut socket, &line)?;
        }
        sent = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_buttons_are_in_the_order_of_the_games_names() {
        let names: Vec<&str> = BUTTONS.iter().map(|(_, name)| *name).collect();
        assert_eq!(names, pad::NAMES);
    }

    #[test]
    fn no_button_is_mapped_twice() {
        let mut seen = 0u32;
        for (action, _) in BUTTONS {
            assert_eq!(seen & action.bit(), 0, "{action:?} twice");
            seen |= action.bit();
        }
    }

    #[test]
    fn a_first_start_writes_the_settings_and_a_later_one_leaves_them() {
        let dir = std::env::temp_dir().join(format!("solhost-native-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let setup = Setup {
            program: "/bin/true".into(),
            resources: dir.clone(),
            files: dir.clone(),
            socket: dir.join("socket"),
            distance: 2,
            size: (1280, 720),
            atlas: 4096,
        };
        setup.first_settings().unwrap();
        let graphics = dir.join("horizon-graphics.txt");
        assert_eq!(std::fs::read_to_string(&graphics).unwrap(), FIRST_SETTINGS[0].1);
        std::fs::write(&graphics, "textureBudgetMiB:6\n").unwrap();
        setup.first_settings().unwrap();
        assert_eq!(std::fs::read_to_string(&graphics).unwrap(), "textureBudgetMiB:6\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A game that has stopped reading its socket does not hold the host for ever: neither a held button nor
    /// the quit that solui sends gets through, but the write ends in its timeout and the game counts as gone,
    /// which `run` ends by killing it.
    #[test]
    fn a_game_that_stops_reading_its_socket_ends_the_wait_for_room() {
        let (mut host, game) = UnixStream::pair().unwrap();
        // The game's side is open and never read: fill the host's side until it takes no more.
        host.set_nonblocking(true).unwrap();
        while host.write(&[b'x'; 4096]).is_ok() {}
        host.set_nonblocking(false).unwrap();
        host.set_write_timeout(Some(Duration::from_millis(200))).unwrap();
        let started = Instant::now();
        assert_eq!(send(&mut host, "pad south down"), Err("the game does not read its socket".to_owned()));
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());

        // The quit solui asks for, with the game's process there to be asked about: it gets the same.
        let stop = AtomicBool::new(true);
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let mut input = Input::open();
        let ended = talk(host, &mut child, &mut input, &stop);
        let _ = child.kill();
        let _ = child.wait();
        drop(game);
        assert_eq!(ended.unwrap_err().to_string(), "the game does not read its socket");
    }

    #[test]
    fn only_horizon_is_native() {
        assert!(is_native("horizon"));
        assert!(!is_native("nes"));
    }
}
