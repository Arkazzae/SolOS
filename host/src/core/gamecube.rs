//! The GameCube (cores/gamecube): a disc image (ISO, GCM or RVZ) booted through its own apploader and
//! read as the game asks, its video interface's picture and its audio DMA's 32 kHz stereo sound,
//! stretched to the host's 48 kHz. The memory card in slot A is one per profile, shared by all games.
//! The host formats an empty card on first use and writes it back when a game saves.
//!
//! Launched by the library or with `solhost gamecube GAME.rvz`. The library marks it experimental.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use disc::gamecube::Disc;
use gamecube::GameCube as Machine;
use gamecube::devices::*;
use solui::input::{Action, PLAYERS};

use super::{Core, buttons};

/// Instructions a frame may take at most, should the video interface stop counting fields: a field is
/// about 8 million clocks.
const FRAME_BUDGET: u64 = 40_000_000;
/// The audio DMA's rate, and the host's.
const DMA_HZ: usize = 32_000;
const HOST_HZ: usize = 48_000;

/// A Redump pair uses the same filename apart from (Disc 1) and (Disc 2).
/// Always verify the game and maker codes before presenting a replacement.
struct Pair {
    paths: [PathBuf; 2],
    id: [u8; 6],
    start: usize,
    current: usize,
}

impl Pair {
    fn find(path: &Path, image: &mut Disc) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        let pos = name.to_ascii_lowercase().find("(disc ")? + 6;
        let (start, other) = match name.get(pos..pos + 2)? {
            "1)" => (1, "2"),
            "2)" => (2, "1"),
            _ => return None,
        };
        let mut sibling = name.to_owned();
        sibling.replace_range(pos..pos + 1, other);
        let mut paths = [path.to_owned(), path.to_owned()];
        paths[2 - start] = path.with_file_name(sibling);
        if !paths[2 - start].is_file() {
            return None;
        }
        let mut header = [0; 7];
        image.read_at(0, &mut header).ok()?;
        (header[6] as usize + 1 == start).then(|| Self {
            paths, id: header[..6].try_into().unwrap(), start, current: start,
        })
    }

    fn open(&self, n: usize) -> Result<Disc, String> {
        let path = n.checked_sub(1).and_then(|i| self.paths.get(i)).ok_or_else(|| format!("no disc {n}"))?;
        let mut image = Disc::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut header = [0; 7];
        image.read_at(0, &mut header).map_err(|e| e.to_string())?;
        if header[..6] != self.id || header[6] as usize + 1 != n {
            return Err(format!("{}: wrong game or disc number", path.display()));
        }
        Ok(image)
    }
}

const DISC_STATE: &[u8] = b"SOL-GC-DISC";

pub struct GameCube {
    machine: Machine,
    disc: Disc,
    pair: Option<Pair>,
    card: PathBuf,
    picture: Vec<u16>,
    size: (usize, usize),
    sound: Vec<i16>,
    /// The audio DMA's frames not handed to the host yet, left first.
    queued: std::collections::VecDeque<[i16; 2]>,
    /// The 48 kHz frames handed over so far, and the fields run.
    handed: u64,
    fields: u64,
    /// Work spent on the current video field across host input polls.
    field_instructions: u64,
    visible: bool,
    pads: [PadInput; PLAYERS],
    card_dirty: bool,
    /// Why the game stopped, once told.
    stopped: Option<String>,
}

/// Where the memory card is: beside the saves of the other consoles, in the current profile's folder
/// (saves::root; SOLHOST_SAVES puts it elsewhere, for tests).
fn card_path() -> PathBuf {
    card_in(&crate::saves::root())
}

fn card_in(saves: &Path) -> PathBuf {
    saves.join("gamecube/card-a.raw")
}

impl GameCube {
    pub fn new(path: &Path) -> Result<GameCube, String> {
        if path.file_stem().and_then(|s| s.to_str()).is_some_and(solui::games::reserved_gamecube_stem) {
            return Err(format!("{}: reserved GameCube save name, rename the disc image", path.display()));
        }
        let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let mut disc = Disc::open(path).map_err(|e| fail(&e))?;
        let pair = Pair::find(path, &mut disc);
        let mut machine = Machine::boot_disc(&mut |offset, out| disc.read_at(offset, out).map_err(|_| ()))
            .map_err(|e| fail(&e))?;
        machine.jit.enabled = true;
        let card = card_path();
        let data = match std::fs::read(&card) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => gamecube::card::format(gamecube::card::MBIT_251, 0),
            Err(e) => return Err(format!("{}: {e}", card.display())),
        };
        machine.set_memory_card(0, Some(data)).map_err(|e| format!("{}: {e}", card.display()))?;
        Ok(GameCube {
            machine,
            disc,
            pair,
            card,
            picture: vec![0; 640 * 480],
            size: (640, 480),
            sound: Vec::new(),
            queued: std::collections::VecDeque::new(),
            handed: 0,
            fields: 0,
            field_instructions: 0,
            visible: false,
            pads: std::array::from_fn(|i| PadInput { connected: i == 0, ..PadInput::default() }),
            card_dirty: false,
            stopped: None,
        })
    }

    /// On slow boards a field can take seconds. Yield to the host for menu,
    /// pad and shutdown events without presenting or counting a partial field.
    fn advance_field(&mut self) -> Result<bool, String> {
        let start = Instant::now();
        let field = self.machine.memory().devices.fields;
        while self.field_instructions < FRAME_BUDGET {
            let budget = (FRAME_BUDGET - self.field_instructions).min(128_000);
            let (ran, result) = self.machine.run_slice(budget);
            self.field_instructions += ran;
            result.map_err(|e| e.to_string())?;
            if let Some(request) = self.machine.memory_mut().devices.take_disc_request() {
                let mut data = vec![0; request.length];
                let read = self.disc.read_at(request.offset, &mut data);
                self.machine.cpu_mut().reservation = None;
                self.machine
                    .memory_mut()
                    .complete_disc_read(&request, read.map(|()| data.as_slice()).map_err(|_| ()))
                    .map_err(|e| e.to_string())?;
            }
            // The drive's audio stream, read ahead; a failed read leaves it silent.
            if let Some((offset, length)) = self.machine.memory_mut().devices.take_stream_request() {
                let mut data = vec![0; length];
                let read = self.disc.read_at(offset, &mut data).is_ok();
                self.machine.memory_mut().devices.complete_stream_read(offset, if read { &data } else { &[] });
            }
            // Drain the UART promptly, otherwise every CPU slice asks the host to take it.
            let text = self.machine.memory_mut().devices.take_debug_output();
            if !text.is_empty() {
                eprint!("{}", String::from_utf8_lossy(&text));
            }
            if self.machine.memory().devices.fields != field {
                self.field_instructions = 0;
                return Ok(true);
            }
            if start.elapsed() >= Duration::from_millis(40) && self.machine.snapshot_ready() {
                return Ok(false);
            }
        }
        Err("video field timed out".into())
    }

    /// The memory card back to its file when the game wrote to it, through a temporary file.
    fn keep_card(&mut self) {
        self.card_dirty |= self.machine.take_memory_card_changed(0);
        if !self.card_dirty {
            return;
        }
        let Some(data) = self.machine.memory_card(0) else { return };
        let written = self.card.parent().map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| solui::store::write_atomic(&self.card, data));
        match written {
            Ok(()) => self.card_dirty = false,
            Err(e) => eprintln!("solhost: the GameCube's memory card {}: {e}", self.card.display()),
        }
    }
}

impl Drop for GameCube {
    fn drop(&mut self) {
        if self.card_dirty {
            self.keep_card();
        }
    }
}

impl Core for GameCube {
    fn discs(&self) -> Option<(usize, usize)> {
        self.pair.as_ref().map(|pair| (pair.current, 2))
    }

    fn change_disc(&mut self, n: usize) -> Result<(), String> {
        let pair = self.pair.as_mut().ok_or("no second disc")?;
        if n != pair.current {
            let image = pair.open(n)?;
            self.machine.memory_mut().devices.replace_disc()?;
            self.disc = image;
            pair.current = n;
        }
        Ok(())
    }

    fn size(&self) -> (usize, usize) {
        self.size
    }

    /// A 640-wide picture filled a 4:3 screen.
    fn aspect(&self) -> f64 {
        (4.0 / 3.0) / (self.size.0 as f64 / self.size.1 as f64)
    }

    fn lines(&self) -> usize {
        super::interlaced_lines(self.size.1)
    }

    /// The pad has A, B, X and Y.
    fn lettered(&self) -> bool {
        true
    }

    /// The left stick is the control stick, the right one the C stick; the d-pad stays the d-pad.
    fn takes_stick(&self) -> bool {
        true
    }

    fn set_players(&mut self, players: usize) {
        for (i, pad) in self.pads.iter_mut().enumerate() {
            pad.connected = i < players.max(1);
        }
    }

    fn sticks(&mut self, left: [(f32, f32); PLAYERS], right: [(f32, f32); PLAYERS]) {
        for (i, pad) in self.pads.iter_mut().enumerate() {
            (pad.stick_x, pad.stick_y) = stick_byte(left[i].0, left[i].1);
            (pad.c_stick_x, pad.c_stick_y) = stick_byte(right[i].0, right[i].1);
        }
    }

    fn triggers(&mut self, at: [(u8, u8); PLAYERS]) {
        for (pad, (left, right)) in self.pads.iter_mut().zip(at) {
            pad.trigger_l = left;
            pad.trigger_r = right;
        }
    }

    fn motors(&self) -> [bool; PLAYERS] {
        self.machine.memory().devices.pad_motors()
    }

    fn outcome(&self) -> Option<Result<(), String>> {
        self.stopped.as_ref().map(|why| Err(format!("GameCube stopped: {why}")))
    }

    fn state_has_sram(&self) -> bool {
        false
    }

    /// GX on the GPU where it has OpenGL ES 3.1 with what the renderer uses (the Pi 5), unless
    /// SOLHOST_GX=software asks for the software fill; elsewhere the fill stays in software.
    fn attach_gl(&mut self, gl: &dyn Fn() -> glow::Context) {
        if std::env::var("SOLHOST_GX").as_deref() == Ok("software") {
            return;
        }
        let context = gl();
        if !gamecube_gl::GlRenderer::supported(&context) {
            return;
        }
        // GX and its renderer on a thread of their own, on a context of their own. On the machine's
        // thread and the display's context only if that cannot be had.
        let same_thread = std::env::var("SOLHOST_GX").as_deref() == Ok("same-thread");
        let threaded = !same_thread
            && self.machine.memory_mut().devices.gx.set_renderer_thread(Box::new(|| match gamecube_gl::GlRenderer::headless() {
                Ok(renderer) => Some(Box::new(renderer) as Box<dyn gamecube::gx::Renderer>),
                Err(error) => {
                    eprintln!("gamecube: no context for the GX thread: {error}");
                    None
                }
            }));
        if threaded {
            eprintln!("gamecube: GX on the GPU, on its own thread");
            return;
        }
        // Safety: the display's context is current on this thread for the whole game.
        match unsafe { gamecube_gl::GlRenderer::new(context) } {
            Ok(renderer) => {
                self.machine.memory_mut().devices.gx.set_renderer(Some(Box::new(renderer)));
                self.machine.memory_mut().devices.gx.renderer_end_frame();
                eprintln!("gamecube: GX on the GPU");
            }
            Err(error) => eprintln!("gamecube: GX stays in software: {error}"),
        }
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    fn run_frame_players(&mut self, pads: [u32; PLAYERS]) {
        while !self.run_slice(pads) {}
    }

    fn startup_note(&self) -> Option<String> {
        (!self.visible).then(|| {
            let label = if solui::model::english() { "Starting GameCube" } else { "Uruchamianie GameCube" };
            let steps = self.machine.instructions();
            format!("{label} · {}.{:02} M", steps / 1_000_000, steps / 10_000 % 100)
        })
    }

    fn run_slice(&mut self, pads: [u32; PLAYERS]) -> bool {
        // Bottom A, left B, right X, top Y. The right bumper is Z.
        use Action::*;
        let map = [
            (Accept, PAD_A),
            (X, PAD_B),
            (Back, PAD_X),
            (Y, PAD_Y),
            (NextTab, PAD_Z),
            (Menu, PAD_START),
            (Up, PAD_UP),
            (Down, PAD_DOWN),
            (Left, PAD_LEFT),
            (Right, PAD_RIGHT),
        ];
        self.sound.clear();
        if self.stopped.is_some() {
            return true;
        }
        for (pad, bits) in self.pads.iter_mut().zip(pads) {
            pad.buttons = buttons(bits, &map) | trigger_clicks(pad.trigger_l, pad.trigger_r);
        }
        self.machine.memory_mut().devices.set_pads(self.pads);
        let gx = &mut self.machine.memory_mut().devices.gx;
        gx.renderer_begin_frame();
        let field = self.advance_field();
        self.machine.memory_mut().devices.gx.renderer_end_frame();
        self.keep_card();
        match field {
            Ok(false) => return false,
            Err(why) => {
                self.stopped = Some(why);
                return true;
            }
            Ok(true) => {}
        }
        // The DMA's samples (with the disc's audio stream mixed in) come right first; a field's worth
        // of them, stretched to 48 kHz, at most a quarter of a second waiting.
        let samples = self.machine.memory_mut().devices.take_audio();
        self.queued.extend(samples.chunks_exact(2).map(|pair| [pair[1], pair[0]]));
        let excess = self.queued.len().saturating_sub(DMA_HZ / 4);
        self.queued.drain(..excess);
        self.fields += 1;
        let due = self.fields * HOST_HZ as u64 / 60;
        let count = (due - self.handed) as usize;
        let available = self.queued.len().min(count * DMA_HZ / HOST_HZ);
        let taken: Vec<[i16; 2]> = self.queued.drain(..available).collect();
        for i in 0..count {
            let frame = if taken.is_empty() { [0; 2] } else { taken[(i * taken.len() / count).min(taken.len() - 1)] };
            self.sound.extend(frame);
        }
        self.handed = due;
        match self.machine.frame_rgb565(&mut self.picture) {
            Ok(Some(size)) => {
                self.size = size;
                if !self.visible {
                    self.visible = self.picture.iter().any(|&pixel| pixel != self.picture[0]);
                }
            }
            Ok(None) => {}
            Err(e) => eprintln!("solhost: the GameCube's picture: {e}"),
        }
        true
    }

    fn picture(&self, out: &mut [u16]) {
        let n = out.len().min(self.picture.len());
        out[..n].copy_from_slice(&self.picture[..n]);
    }

    fn audio(&self) -> (&[i16], bool) {
        (&self.sound, true)
    }

    /// The whole machine (RAM, ARAM, devices): the disc and the memory card stay outside it.
    fn save_state(&self) -> Vec<u8> {
        let state = self.machine.save_state();
        let Some(pair) = &self.pair else { return state };
        [DISC_STATE, &pair.id, &[pair.current as u8], &state].concat()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        // Check the medium before changing the machine. Legacy states used the launch disc.
        let (state, replacement) = if let Some(bytes) = data.strip_prefix(DISC_STATE) {
            let (header, state) = bytes.split_at_checked(7).ok_or("missing disc ID")?;
            let pair = self.pair.as_ref().ok_or("missing GameCube disc pair")?;
            if header[..6] != pair.id {
                return Err("state belongs to another GameCube game".into());
            }
            let n = usize::from(header[6]);
            (state, Some((n, pair.open(n)?)))
        } else if let Some(pair) = &self.pair && pair.current != pair.start {
            (data, Some((pair.start, pair.open(pair.start)?)))
        } else {
            (data, None)
        };
        self.machine.load_state(state).map_err(|e| e.to_string())?;
        if let (Some(pair), Some((n, image))) = (&mut self.pair, replacement) {
            self.disc = image;
            pair.current = n;
        }
        self.queued.clear();
        self.sound.clear();
        self.picture.fill(0);
        self.field_instructions = 0;
        self.visible = false;
        self.stopped = None;
        Ok(())
    }

    /// The memory card is the console's, kept by the core itself.
    fn sram(&self) -> Option<Vec<u8>> {
        None
    }

    fn load_sram(&mut self, _data: &[u8]) {}
}

/// The digital switch clicks near the end of the analog travel.
fn trigger_clicks(left: u8, right: u8) -> u16 {
    (u16::from(left >= 240) * PAD_L) | (u16::from(right >= 240) * PAD_R)
}

/// A stick's position, -1 to 1 each way (right and down positive), as the GameCube's pad gives it:
/// 128 in the middle, up larger.
fn stick_byte(x: f32, y: f32) -> (u8, u8) {
    let to = |v: f32| ((v.clamp(-1.0, 1.0) + 1.0) * 127.5).round() as u8;
    (to(x), to(-y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_trigger_travel_does_not_click() {
        assert_eq!(trigger_clicks(128, 0), 0);
        assert_eq!(trigger_clicks(255, 100), PAD_L);
        assert_eq!(trigger_clicks(0, 240), PAD_R);
        assert_eq!(trigger_clicks(255, 255), PAD_L | PAD_R);
    }

    /// The card is a file under the saves root, which is the profile's: nothing is kept at /data/saves.
    #[test]
    fn the_memory_card_is_in_the_profiles_saves() {
        assert_eq!(card_in(Path::new("/data/users/2/saves")), Path::new("/data/users/2/saves/gamecube/card-a.raw"));
    }

    /// A real disc (GAMECUBE_DISC=path cargo test --release gamecube -- --ignored): 120 fields give a
    /// picture of more than one colour and 800 stereo frames of sound each.
    #[test]
    #[ignore]
    fn a_disc_runs_fields_with_picture_and_sound() {
        let path = std::env::var_os("GAMECUBE_DISC").expect("set GAMECUBE_DISC to a bootable disc image");
        let mut core = GameCube::new(Path::new(&path)).unwrap();
        let mut audible = false;
        for _ in 0..120 {
            core.run_frame(0);
            assert_eq!(core.audio().0.len(), 2 * HOST_HZ / 60);
            audible |= core.audio().0.iter().any(|&sample| sample != 0);
        }
        assert!(audible, "choose a disc with sound during its first 120 fields");
        assert!(core.stopped.is_none(), "{:?}", core.stopped);
        let (width, height) = core.size();
        let mut picture = vec![0; width * height];
        core.picture(&mut picture);
        picture.sort_unstable();
        picture.dedup();
        assert!(picture.len() > 1, "a picture of one colour");
    }
}
