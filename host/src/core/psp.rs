//! The PSP (cores/psp): a UMD's ISO image, read as the game asks for its files, a 480x272 picture and
//! 48 kHz stereo sound. The kernel is the core's own (HLE); the game's saves go to a Memory Stick
//! directory beside the other consoles' saves, with the virtual console's key outside it, so they
//! need no sram of the host's. The core's own decoders play the music (ATRAC3plus, ATRAC3, MP3) and the
//! movies (H.264).
//!
//! The system dialogs a game opens (messages, the save and load list, the keyboard) are the core's
//! `host::dialogs`: answered with the pad once a frame while the game runs on beneath, and drawn over
//! its picture. The core has no save states, so there is no Quick Resume.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use psp::host::{console_crypto_host::ConsoleCryptoHost, dialogs::Dialogs, iso, storage_fs::GameFs};
use psp::codecs::Codecs;
use solui::input::Action;

use super::{Core, buttons};

/// The PSP's frame: its display runs at 60000/1001 Hz.
const FRAME_US: f64 = 1_001_000.0 / 60.0;
/// A frame's instructions at most, should the clock stop (it moves with every instruction, so a frame
/// takes about four million at 222 MHz).
const FRAME_BUDGET: u64 = 20_000_000;

pub struct Psp {
    psp: psp::Psp,
    /// The PSP time the next frame ends at.
    until: f64,
    picture: Vec<u16>,
    sound: Vec<i16>,
    /// Sound the core has made and the host has not had yet: the core hands it over in blocks as the
    /// game queues them, the host wants a frame's worth (800 or 801) each frame.
    queued: std::collections::VecDeque<[i16; 2]>,
    /// The 48 kHz frames handed to the host so far, and the PSP frames run.
    handed: u64,
    frames: u64,
    /// The nub, as the core takes it (128 in the middle).
    nub: (u8, u8),
    /// Return to the library on a guest exit or a fatal emulation error.
    stopped: Option<Result<(), String>>,
    /// The system dialog open, if any.
    dialogs: Dialogs,
}

/// All the PSP games in the current profile share a Memory Stick.
fn psp_in(saves: &Path) -> PathBuf {
    saves.join("psp")
}

/// Enable the GPU by default only for the tested US release of Tekken 6.
/// The first field of UMD_DATA.BIN identifies the disc even if its ISO was renamed.
fn use_gpu(file: &mut (impl Read + Seek), setting: Option<&str>) -> bool {
    match setting {
        Some("0") => return false,
        Some("1") => return true,
        _ => {}
    }
    let Ok(Some(entry)) = iso::IsoIndex::open(file).and_then(|iso| iso.lookup(file, "UMD_DATA.BIN")) else {
        return false;
    };
    const TEKKEN_6: &[u8; 11] = b"ULUS-10466|";
    let mut prefix = [0; TEKKEN_6.len()];
    !entry.is_directory
        && entry.size >= prefix.len() as u64
        && file.seek(SeekFrom::Start(entry.offset)).is_ok()
        && file.read_exact(&mut prefix).is_ok()
        && &prefix == TEKKEN_6
}

impl Psp {
    pub fn new(path: &Path) -> Result<Psp, String> {
        Self::open_in(path, &crate::saves::root())
    }

    fn open_in(path: &Path, saves: &Path) -> Result<Psp, String> {
        // The per-game time record uses the disc's stem next to the shared Memory Stick.
        if path.file_stem().and_then(|s| s.to_str()).is_some_and(solui::games::reserved_psp_stem) {
            return Err(format!("{}: reserved PSP save name, rename the disc image", path.display()));
        }
        let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let mut file = std::fs::File::open(path).map_err(|e| fail(&e))?;
        let program = iso::read_program(&mut file).map_err(|e| fail(&e))?;
        let mut psp = psp::Psp::boot_elf(&program.bytes).map_err(|e| fail(&e))?;
        let root = psp_in(saves);
        let stick = root.join("memory-stick");
        std::fs::create_dir_all(&stick).map_err(|e| fail(&e))?;
        psp.attach_filesystem(Box::new(GameFs::open(path, &stick).map_err(|e| fail(&e))?)).map_err(|e| fail(&e))?;
        let key = ConsoleCryptoHost::open(&stick, root.join("console-key")).map_err(|e| fail(&e))?;
        psp.attach_console_crypto(Box::new(key)).map_err(|e| fail(&e))?;
        psp.attach_atrac_decoder(Box::new(Codecs)).map_err(|e| fail(&e))?;
        psp.attach_mpeg_decoder(Box::new(Codecs)).map_err(|e| fail(&e))?;
        psp.attach_mp3_decoder(Box::new(Codecs)).map_err(|e| fail(&e))?;
        psp.set_rtc(super::unix_time(), 0).map_err(|e| fail(&e))?;
        if use_gpu(&mut file, std::env::var("SOL_PSP_GPU").ok().as_deref()) {
            match psp_gl::fast::FastRenderer::new() {
                Ok(renderer) => {
                    psp.set_scene_renderer(Box::new(renderer));
                    eprintln!("solhost: PSP graphics on the GPU");
                }
                Err(e) => eprintln!("solhost: using PSP software rendering, GPU initialization failed: {e}"),
            }
        }
        // The game runs on under a dialog; `run_frame` answers it between frames.
        psp.set_pause_for_dialogs(false);
        Ok(Psp {
            psp,
            until: 0.0,
            picture: vec![0; 480 * 272],
            sound: Vec::new(),
            queued: std::collections::VecDeque::new(),
            handed: 0,
            frames: 0,
            nub: (128, 128),
            stopped: None,
            dialogs: Dialogs::default(),
        })
    }
}

impl Core for Psp {
    fn size(&self) -> (usize, usize) {
        (480, 272)
    }

    /// Cross, circle, square and triangle, not letters.
    fn lettered(&self) -> bool {
        false
    }

    /// The left stick is the nub; the d-pad stays the d-pad.
    fn takes_stick(&self) -> bool {
        true
    }

    fn supports_states(&self) -> bool {
        false
    }

    fn outcome(&self) -> Option<Result<(), String>> {
        self.stopped.clone()
    }

    fn stick(&mut self, (x, y): (f32, f32)) {
        let to = |v: f32| ((v.clamp(-1.0, 1.0) + 1.0) * 127.5).round() as u8;
        self.nub = (to(x), to(y));
    }

    /// The cross on the bottom button, the circle on the right one, as the shapes sit; the bumpers and the
    /// triggers are L and R; Menu and View are Start and Select.
    fn run_frame(&mut self, pad: u32) {
        use Action::*;
        use psp::buttons as b;
        let map = [
            (Accept, b::CROSS),
            (Back, b::CIRCLE),
            (X, b::SQUARE),
            (Y, b::TRIANGLE),
            (PrevTab, b::L),
            (NextTab, b::R),
            (PrevPage, b::L),
            (NextPage, b::R),
            (View, b::SELECT),
            (Menu, b::START),
            (Up, b::UP),
            (Down, b::DOWN),
            (Left, b::LEFT),
            (Right, b::RIGHT),
        ];
        self.sound.clear();
        if self.stopped.is_some() {
            return;
        }
        let held = buttons(pad, &map);
        self.psp.set_input(held, self.nub.0, self.nub.1);
        if let Err(e) = self.dialogs.update(&mut self.psp, held) {
            self.stopped = Some(Err(format!("PSP dialog: {e}")));
            return;
        }
        self.until += FRAME_US;
        // The HLE handles syscalls and wakes threads with deadlines itself. An unhandled
        // trap or a kernel with no runnable thread would otherwise show the last frame forever.
        use psp::StopReason;
        self.stopped = match self.psp.run_until(self.until as u64, FRAME_BUDGET) {
            Ok(result) => match result.reason {
                StopReason::BudgetExhausted => None,
                StopReason::Exited { status: 0 } => Some(Ok(())),
                reason => Some(Err(format!("PSP stopped at {:#010x}: {reason:?}", self.psp.cpu().pc))),
            },
            Err(e) => Some(Err(format!("PSP stopped: {e}"))),
        };
        if self.stopped.is_some() {
            return;
        }
        // A frame's worth of sound, whatever came: silence when the game made less, and at most a quarter
        // of a second waiting, so a burst does not turn into a delay.
        self.queued.extend(self.psp.drain_audio(48_000));
        let excess = self.queued.len().saturating_sub(12_000);
        self.queued.drain(..excess);
        self.frames += 1;
        let due = (self.frames as f64 * FRAME_US * 0.048) as u64;
        for _ in self.handed..due {
            self.sound.extend(self.queued.pop_front().unwrap_or([0; 2]));
        }
        self.handed = due;
        // Only the dialog compositor needs an intermediate RGBA image.
        if !self.dialogs.showing() {
            if let Err(e) = self.psp.frame_rgb565(&mut self.picture) {
                eprintln!("solhost: the PSP's picture: {e}");
            }
            return;
        }
        match self.psp.frame() {
            Ok(Some(mut frame)) if frame.width == 480 && frame.height == 272 => {
                self.dialogs.composite(&mut frame);
                for (o, p) in self.picture.iter_mut().zip(frame.rgba.chunks_exact(4)) {
                    *o = (u16::from(p[0]) >> 3) << 11 | (u16::from(p[1]) >> 2) << 5 | u16::from(p[2]) >> 3;
                }
            }
            Ok(_) => {}
            Err(e) => eprintln!("solhost: the PSP's picture: {e}"),
        }
    }

    fn picture(&self, out: &mut [u16]) {
        out.copy_from_slice(&self.picture);
    }

    fn audio(&self) -> (&[i16], bool) {
        (&self.sound, true)
    }

    /// The host checks `supports_states` before requesting a snapshot.
    fn save_state(&self) -> Vec<u8> {
        Vec::new()
    }

    fn load_state(&mut self, _data: &[u8]) -> Result<(), String> {
        Err("the PSP core has no save states yet".into())
    }

    /// The game saves to its Memory Stick itself.
    fn sram(&self) -> Option<Vec<u8>> {
        None
    }

    fn load_sram(&mut self, _data: &[u8]) {}
}

#[cfg(test)]
#[path = "../../../cores/psp/tests/common/iso_image.rs"]
mod iso_image;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_us_tekken_disc_gets_the_gpu_by_default() {
        use iso_image::{BLOCK, EBOOT, ROOT, directory, image, record};
        // A signature anywhere outside the UMD data file must not enable the GPU.
        let mut file = std::io::Cursor::new(image(b"ULUS-10466|1", None));
        assert!(!use_gpu(&mut file, None));
        assert!(use_gpu(&mut file, Some("1")));
        let umd = |size| record(b"UMD_DATA.BIN;1", EBOOT, size, false);
        directory(file.get_mut(), ROOT, &[umd(10)]);
        assert!(!use_gpu(&mut file, None));
        directory(file.get_mut(), ROOT, &[umd(12)]);
        assert!(use_gpu(&mut file, None));
        assert!(!use_gpu(&mut file, Some("0")));
        file.get_mut()[EBOOT * BLOCK + 9] = b'7';
        assert!(!use_gpu(&mut file, None));
    }

    /// The Memory Stick and the console's key are under the saves root, which is the profile's: nothing is
    /// kept at /data/saves.
    #[test]
    fn the_memory_stick_is_in_the_profiles_saves() {
        assert_eq!(psp_in(Path::new("/data/users/2/saves")), Path::new("/data/users/2/saves/psp"));
    }

    #[test]
    fn a_disc_cannot_use_the_memory_stick_or_console_key_as_its_save_folder() {
        for file in ["memory-stick.iso", "Console-Key.ISO"] {
            assert!(matches!(Psp::new(Path::new(file)), Err(e) if e.contains("reserved PSP save name")));
        }
    }

    /// The saved profile matters here. Declining to save skips the PARAM.SFO probe
    /// that used to leave Arcade Battle spinning before character selection.
    #[test]
    #[ignore = "requires Tekken 6 (ULUS-10466) in PSP_TK6_ISO"]
    fn psp_tekken6_starts_an_arcade_fight_with_a_saved_profile() {
        use Action::*;
        let path = std::env::var_os("PSP_TK6_ISO").expect("set PSP_TK6_ISO to the US disc image");
        let mut disc = std::fs::File::open(&path).unwrap();
        assert!(use_gpu(&mut disc, None));
        assert!(!use_gpu(&mut disc, Some("0")));
        let root = std::env::temp_dir().join(format!("solhost-tk6-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let mut game = Psp::open_in(Path::new(&path), &root).unwrap();
        let mut fighting = 0;
        let mut audible = 0;
        // Optional real-time soak. Start the clock only in the first round, after loading.
        let paced = std::env::var("PSP_TK6_PACED").map_or(0, |n| n.parse::<u64>().unwrap());
        let mut start = None;
        let mut last = vec![0u16; 480 * 272];
        let mut previous = last.clone();
        let (mut changed, mut late, mut sound) = (0_u64, 0_u64, 0_u64);
        for frame in 1..=2820 + paced.max(240) {
            if frame == 2821 && paced != 0 {
                start = Some(std::time::Instant::now());
            }
            // Skip the opening, accept the default profile and save, enter Arcade
            // Battle and pick Lars. Start here would back out of character select.
            let pad = if (270..2820).contains(&frame) && frame % 90 < 12 {
                if frame < 1350 && (frame / 90).is_multiple_of(2) { Menu.bit() } else { Accept.bit() }
            } else if frame >= 2820 && frame % 30 < 8 {
                Right.bit() | if frame % 60 < 8 { X.bit() } else { Y.bit() }
            } else {
                0
            };
            game.run_frame(pad);
            assert_eq!(game.outcome(), None, "frame {frame}");
            if let Some(t) = start {
                game.picture(&mut last);
                changed += u64::from(last != previous);
                std::mem::swap(&mut last, &mut previous);
                sound += u64::from(game.sound.iter().any(|&v| v != 0));
                let deadline = std::time::Duration::from_secs_f64((frame - 2820) as f64 * FRAME_US / 1e6);
                let elapsed = t.elapsed();
                late += u64::from(elapsed > deadline);
                std::thread::sleep(deadline.saturating_sub(elapsed));
            }
            if frame >= 2700 {
                // Both turquoise health bars appear together only in battle.
                let mut bars = game.picture[12 * 480..30 * 480].chunks_exact(480);
                let green = |p: u16| p >> 11 < 6 && (p >> 5) & 63 > 36 && p & 31 > 9;
                if bars.any(|row| {
                    row[..215].iter().filter(|&&p| green(p)).count() > 100
                        && row[265..].iter().filter(|&&p| green(p)).count() > 100
                }) {
                    fighting += 1;
                    audible += usize::from(game.sound.iter().any(|&v| v != 0));
                }
            }
        }
        if let Some(t) = start {
            let seconds = t.elapsed().as_secs_f64();
            let frames = paced.max(240);
            eprintln!("battle frames={frames} changed={changed} audible={sound} late={late} seconds={seconds:.3} fps={:.3}", frames as f64 / seconds);
            assert!(changed > frames / 2 && sound > frames / 2);
        }
        let saved = root.join("psp/memory-stick/PSP/SAVEDATA/ULUS10466SYSDATA/MAINDATA.SAV").is_file();
        drop(game);
        std::fs::remove_dir_all(root).unwrap();
        assert!(saved, "the game did not create its profile");
        assert!(fighting >= 120, "only {fighting} frames with both health bars");
        assert!(audible >= 60, "only {audible} battle frames with sound");
    }

    /// Optional real-disc test. Run with PSP_FF1_ISO pointing to the US Final Fantasy UMD.
    /// A fresh profile keeps the script independent of existing saves and language settings.
    #[test]
    #[ignore = "requires Final Fantasy (ULUS-10251)"]
    fn psp_ff1_walks_on_the_world_map() {
        use Action::*;
        let Some(path) = std::env::var_os("PSP_FF1_ISO") else { return };
        assert!(!use_gpu(&mut std::fs::File::open(&path).unwrap(), None));
        let root = std::env::temp_dir().join(format!("solhost-ff1-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let mut game = Psp::open_in(Path::new(&path), &root).unwrap();
        // Skip the opening, select English, auto-name each party member with Select, then start.
        let taps = [
            (270, Accept), (360, Menu), (450, Accept), (540, Menu), (630, Accept), (720, Menu),
            (810, Accept), (900, View), (960, Down), (1010, View), (1070, Down), (1120, View),
            (1180, Down), (1230, View), (1290, Menu), (1400, Accept),
            (1550, Accept), (1650, Menu), (1800, Accept), (2000, Menu), (2170, Accept),
            (2350, Menu), (2510, Accept), (2670, Menu), (2900, Accept),
        ];
        let mut audible = 0;
        let mut before = Vec::new();
        for frame in 1..=3330 {
            let pad = if frame >= 3200 {
                Right.bit()
            } else {
                taps.iter().find_map(|&(at, action)| {
                    let held = if action == Down { 7 } else { 12 };
                    (at..at + held).contains(&frame).then(|| action.bit())
                }).unwrap_or(0)
            };
            game.run_frame(pad);
            assert_eq!(game.outcome(), None, "frame {frame}");
            let (sound, stereo) = game.audio();
            assert!(stereo && matches!(sound.len(), 1600 | 1602));
            audible += usize::from(sound.iter().any(|&v| v != 0));
            if frame == 3150 {
                before.clone_from(&game.picture);
            }
        }
        let changed = before.iter().zip(&game.picture).filter(|(a, b)| a != b).count();
        assert!(changed > 480 * 272 / 2, "map did not scroll: {changed} pixels changed");
        assert!(audible > 1000, "only {audible} frames with sound");
        assert!(root.join("psp/memory-stick/PSP/SAVEDATA/ULUS10251DATA00/SAVE.BIN").is_file());
        drop(game);
        std::fs::remove_dir_all(root).unwrap();
    }
}
