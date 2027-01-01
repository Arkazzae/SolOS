//! Headless runner with scripted pads, battery saves, snapshots and WAV/PPM.
#[path = "../msu_files.rs"]
mod msu_files;

use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: run-snes ROM FRAMES OUT.ppm [EVERY] [--wav SOUND.wav]\n\
    [--press [2:]BUTTON@FRAME[:DURATION]]... [--warmup FRAMES]\n\
    [--save SRAM.srm] [--load-state STATE] [--save-state STATE] [--counters] [--samples OUT]\n\
    [--ppu-threads COUNT] [--verify-ppu-thread] [--wram FRAME[,FRAME]...] [--firmware CHIP.rom]\n\
    [--spc FRAME:OUT.spc] [--slot-b CART] [--sgb GAME.gb]\n\
\n\
The PPU draws its lines on two threads of their own, or COUNT (0 draws on\n\
the machine's); --verify-ppu-thread also runs the machine drawing on its own\n\
thread and compares the picture and sound every frame, and the whole state\n\
every 30.\n\
\n\
--counters (on the console's ARM) reads the CPU's counters over the timed\n\
frames; --samples OUT samples where the code spends its cycles, into OUT\n\
as lines of thread, code address and samples (for llvm-symbolizer).\n\
\n\
--wram writes the 128 KiB of WRAM after each FRAME given, next to OUT.ppm as\n\
OUT-FRAME.wram, for comparisons with other emulators' memory.\n\
\n\
--firmware supplies a cartridge processor image. ST011 (52 KiB) and ST018\n\
(160 KiB) require one. ST010 and DSP-1 through DSP-4 can run without one.\n\
For Sufami Turbo or Satellaview, pass the game as ROM and the base BIOS\n\
through --firmware. --slot-b adds a second Sufami Turbo game.\n\
For Super Game Boy, pass the SNES system ROM as ROM and --sgb GAME.gb.\n\
Game.msu beside Game.sfc (or Game.gb) enables MSU-1 and Game-N.pcm tracks.\n\
--save includes the clock on RTC boards. Headless time starts at 2000-01-01\n\
and advances only during emulation.\n\
\n\
--spc writes the sound CPU's state after FRAME as an SPC file, for comparing\n\
the DSP with other players (examples/play-spc.rs plays it on this core).";

struct Press {
    port: usize,
    button: u16,
    first: u32,
    end: u32,
}

struct Options {
    rom: PathBuf,
    frames: u32,
    picture: PathBuf,
    every: Option<u32>,
    wav: Option<PathBuf>,
    save: Option<PathBuf>,
    load_state: Option<PathBuf>,
    save_state: Option<PathBuf>,
    warmup: u32,
    presses: Vec<Press>,
    counters: bool,
    samples: Option<PathBuf>,
    ppu_threads: usize,
    verify_ppu_thread: bool,
    wram: Vec<u32>,
    firmware: Option<PathBuf>,
    slot_b: Option<PathBuf>,
    sgb: Option<PathBuf>,
    spc: Option<(u32, PathBuf)>,
}

impl Options {
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut args = args.into_iter();
        let mut positional = Vec::new();
        let (mut wav, mut save, mut load_state, mut save_state) = (None, None, None, None);
        let mut warmup = 0;
        let mut presses = Vec::new();
        let (mut counters, mut samples) = (false, None);
        let (mut ppu_threads, mut verify_ppu_thread) = (2, false);
        let mut wram = Vec::new();
        let mut firmware = None;
        let mut slot_b = None;
        let mut sgb = None;
        let mut spc = None;
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or_else(|| format!("{arg} requires a value"));
            match arg.as_str() {
                "--wav" => wav = Some(PathBuf::from(value()?)),
                "--save" => save = Some(PathBuf::from(value()?)),
                "--load-state" => load_state = Some(PathBuf::from(value()?)),
                "--save-state" => save_state = Some(PathBuf::from(value()?)),
                "--warmup" => {
                    warmup = value()?.parse().map_err(|_| "invalid warmup frame count")?
                }
                "--press" => presses.push(parse_press(&value()?)?),
                "--counters" => counters = true,
                "--ppu-threads" => ppu_threads = value()?.parse().map_err(|_| "invalid PPU thread count")?,
                "--verify-ppu-thread" => verify_ppu_thread = true,
                "--samples" => samples = Some(PathBuf::from(value()?)),
                "--firmware" => firmware = Some(PathBuf::from(value()?)),
                "--slot-b" => slot_b = Some(PathBuf::from(value()?)),
                "--sgb" => sgb = Some(PathBuf::from(value()?)),
                "--spc" => {
                    let v = value()?;
                    let (frame, path) = v.split_once(':').ok_or("--spc takes FRAME:OUT.spc")?;
                    spc = Some((frame.parse().map_err(|_| "invalid --spc frame")?, PathBuf::from(path)));
                }
                "--wram" => {
                    for frame in value()?.split(',') {
                        wram.push(frame.parse().map_err(|_| "invalid --wram frame")?);
                    }
                }
                "--" => {
                    positional.extend(args);
                    break;
                }
                _ if arg.starts_with('-') => return Err(format!("unknown option {arg}")),
                _ => positional.push(arg),
            }
        }
        if !(3..=4).contains(&positional.len()) {
            return Err(USAGE.into());
        }
        let frames = positional[1].parse().map_err(|_| "invalid frame count")?;
        let every = positional
            .get(3)
            .map(|s| s.parse::<u32>())
            .transpose()
            .map_err(|_| "invalid screenshot interval")?;
        if frames == 0 || every == Some(0) {
            return Err("FRAMES and EVERY must be positive".into());
        }
        if warmup >= frames {
            return Err("--warmup must be smaller than FRAMES".into());
        }
        if sgb.is_some() && (slot_b.is_some() || firmware.is_some()) {
            return Err("--sgb takes the Super Game Boy system ROM as ROM, with no --firmware or --slot-b".into());
        }
        if slot_b.is_some() && firmware.is_none() {
            return Err("--slot-b requires --firmware with the Sufami Turbo BIOS".into());
        }
        Ok(Self {
            rom: positional[0].clone().into(),
            frames,
            picture: positional[2].clone().into(),
            every,
            wav,
            save,
            load_state,
            save_state,
            warmup,
            presses,
            counters,
            samples,
            ppu_threads,
            verify_ppu_thread,
            wram,
            firmware,
            slot_b,
            sgb,
            spc,
        })
    }

    fn game(&self) -> &Path {
        self.sgb.as_deref().unwrap_or(&self.rom)
    }

    fn machine(&self) -> Result<snes::Snes, Box<dyn std::error::Error>> {
        let rom = fs::read(&self.rom)?;
        let firmware = self.firmware.as_ref().map(fs::read).transpose()?;
        let mut snes = if let Some(game) = &self.sgb {
            snes::Snes::super_game_boy(&rom, &fs::read(game)?)?
        } else if let Some(slot_b) = &self.slot_b {
            let bios = firmware.as_deref().ok_or("missing Sufami Turbo BIOS")?;
            snes::Snes::sufami_turbo(bios, &rom, Some(&fs::read(slot_b)?))?
        } else {
            snes::Snes::with_firmware(&rom, firmware.as_deref())?
        };
        snes.set_msu1(msu_files::open(self.game())?);
        Ok(snes)
    }

    fn buttons(&self, frame: u32) -> [u16; 2] {
        let mut buttons = [0; 2];
        for press in &self.presses {
            if (press.first..press.end).contains(&frame) {
                buttons[press.port] |= press.button;
            }
        }
        buttons
    }
}

fn parse_press(value: &str) -> Result<Press, String> {
    let invalid = || format!("invalid press {value:?}: expected [2:]BUTTON@FRAME[:DURATION]");
    let (name, when) = value.split_once('@').ok_or_else(invalid)?;
    let (port, name) = if let Some(name) = name.strip_prefix("2:") {
        (1, name)
    } else {
        (0, name)
    };
    let button = match name.to_ascii_lowercase().as_str() {
        "a" => snes::A,
        "b" => snes::B,
        "x" => snes::X,
        "y" => snes::Y,
        "l" => snes::L,
        "r" => snes::R,
        "start" => snes::START,
        "select" => snes::SELECT,
        "up" => snes::UP,
        "down" => snes::DOWN,
        "left" => snes::LEFT,
        "right" => snes::RIGHT,
        _ => return Err(invalid()),
    };
    let (first, duration) = when.split_once(':').unwrap_or((when, "6"));
    let first: u32 = first.parse().map_err(|_| invalid())?;
    let duration: u32 = duration.parse().map_err(|_| invalid())?;
    let end = first
        .checked_add(duration)
        .filter(|_| first != 0 && duration != 0)
        .ok_or_else(invalid)?;
    Ok(Press {
        port,
        button,
        first,
        end,
    })
}

// Keep path names even for outputs yet to be created. A later numbered
// screenshot may coincide with one of those paths after it has been written.
#[derive(Default)]
struct Paths {
    names: HashSet<PathBuf>,
    #[cfg(unix)]
    files: HashSet<(u64, u64)>,
}

fn parent(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

impl Paths {
    fn reserve(&mut self, path: &Path) -> std::io::Result<bool> {
        let name = path.file_name().ok_or_else(|| std::io::Error::other("missing filename"))?;
        let mut unused = self.names.insert(fs::canonicalize(parent(path))?.join(name));
        if path.try_exists()? || path.is_symlink() {
            // Different names can still refer to the same file.
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let info = fs::metadata(path)?;
                unused &= self.files.insert((info.dev(), info.ino()));
            }
            #[cfg(not(unix))]
            if path.is_symlink() {
                unused &= self.names.insert(fs::canonicalize(path)?);
            }
        }
        Ok(unused)
    }

    fn new(options: &Options) -> Result<Self, Box<dyn std::error::Error>> {
        let mut paths = Self::default();
        for path in [
            Some(&options.rom),
            options.firmware.as_ref(),
            options.slot_b.as_ref(),
            options.sgb.as_ref(),
            // Loading and replacing the same snapshot is intentional.
            options.load_state.as_ref().filter(|p| Some(*p) != options.save_state.as_ref()),
        ].into_iter().flatten() {
            paths.reserve(path)?;
        }
        let data = options.game().with_extension("msu");
        if data.try_exists()? {
            paths.reserve(&data)?;
            // Tracks are opened lazily after the game starts.
            let prefix = format!("{}-", data.file_stem().unwrap_or_default().to_string_lossy());
            for entry in fs::read_dir(parent(&data))? {
                let entry = entry?;
                if let Some(name) = entry.file_name().to_str()
                    && let Some(n) = name.strip_prefix(&prefix).and_then(|s| s.strip_suffix(".pcm"))
                    && n.parse::<u16>().is_ok()
                {
                    paths.reserve(&entry.path())?;
                }
            }
        }
        for path in [
            Some(&options.picture),
            options.wav.as_ref(),
            options.save.as_ref(),
            options.save_state.as_ref(),
            options.samples.as_ref(),
            options.spc.as_ref().map(|(_, path)| path),
        ].into_iter().flatten() {
            paths.output(path)?;
        }
        Ok(paths)
    }

    fn output(&mut self, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        if !self.reserve(path)? {
            return Err(format!("output must differ from media and other outputs: {}", path.display()).into());
        }
        Ok(())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let options = Options::parse(std::env::args().skip(1))?;
    let mut paths = Paths::new(&options)?;
    let mut snes = options.machine()?;
    eprintln!("{:?}", snes.cartridge());
    if let Some(path) = &options.save {
        if snes.save_data().is_none() {
            return Err("--save requires a cartridge with battery SRAM".into());
        }
        match std::fs::read(path) {
            Ok(data) => snes.load_save_data(&data)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    if let Some(path) = &options.load_state {
        snes.load_state(&std::fs::read(path)?)?;
    }
    let mut reference = options.verify_ppu_thread.then(|| snes.clone());
    if let Some(reference) = &mut reference {
        reference.set_ppu_threads(0);
    }
    snes.set_ppu_threads(options.ppu_threads);
    let mut started = std::time::Instant::now();
    #[cfg(target_arch = "arm")]
    let (mut counters, mut samplers) = (None, Vec::new());
    let mut samples = Vec::new();
    let mut pairs = 0;
    let mut peak = 0;
    for frame in 1..=options.frames {
        if frame == options.warmup + 1 {
            started = std::time::Instant::now();
            #[cfg(target_arch = "arm")]
            {
                if options.counters {
                    counters = Some(counters::start());
                }
                if options.samples.is_some() {
                    samplers = counters::samplers();
                }
            }
        }
        snes.run_frame(options.buttons(frame));
        #[cfg(target_arch = "arm")]
        for sampler in &mut samplers {
            sampler.drain();
        }
        if let Some(reference) = &mut reference {
            reference.run_frame(options.buttons(frame));
            let same = snes.frame() == reference.frame() && snes.audio() == reference.audio()
                && (frame % 30 != 0 || snes.save_state() == reference.save_state());
            if !same {
                return Err(format!("frame {frame}: the PPU's thread differs from drawing on the machine's").into());
            }
        }
        pairs += snes.audio().len() / 2;
        peak = peak.max(
            snes.audio()
                .iter()
                .map(|s| s.unsigned_abs())
                .max()
                .unwrap_or(0),
        );
        if options.wav.is_some() {
            samples.extend_from_slice(snes.audio());
        }
        if let Some((at, path)) = &options.spc
            && *at == frame
        {
            std::fs::write(path, snes.spc_snapshot())?;
        }
        if options.wram.contains(&frame) {
            let stem = options.picture.file_stem().unwrap_or_default().to_string_lossy();
            let wram: Vec<u8> = (0..0x20000).map(|i| snes.peek(0x7e0000 + i)).collect();
            let path = options.picture.with_file_name(format!("{stem}-{frame:05}.wram"));
            paths.output(&path)?;
            fs::write(path, wram)?;
        }
        if options.every.is_some_and(|n| frame % n == 0) {
            let stem = options.picture.file_stem().unwrap_or_default().to_string_lossy();
            let path = options.picture.with_file_name(format!("{stem}-{frame:05}.ppm"));
            paths.output(&path)?;
            save_picture(&snes, &path)?;
        }
    }
    let elapsed = started.elapsed().as_secs_f64();
    let measured = options.frames - options.warmup;
    if reference.is_some() {
        eprintln!("PPU thread verified against drawing on the machine's thread every frame");
    }
    #[cfg(target_arch = "arm")]
    {
        if let Some(c) = &counters {
            counters::report(c, measured);
        }
        if let Some(path) = &options.samples {
            let mut out = String::new();
            for s in &samplers {
                let mut seen: Vec<_> = s.seen.iter().collect();
                seen.sort_by(|a, b| b.1.cmp(a.1));
                for (ip, n) in seen {
                    out += &format!("{} {ip:#x} {n}\n", s.name);
                }
            }
            std::fs::write(path, out)?;
        }
    }
    #[cfg(not(target_arch = "arm"))]
    if options.counters || options.samples.is_some() {
        eprintln!("--counters and --samples read an ARM CPU's counters");
    }
    eprintln!(
        "{measured} frames in {elapsed:.3} s ({:.1} fps), warmup {}; {} master clocks",
        f64::from(measured) / elapsed,
        options.warmup,
        snes.clocks()
    );
    eprintln!(
        "{:?}; {}x{}; {pairs} stereo samples at {} Hz, peak {peak}",
        snes.registers(),
        snes.width(),
        snes.height(),
        snes::SAMPLE_HZ
    );
    if options.every.is_none() {
        save_picture(&snes, &options.picture)?;
    }
    if let Some(path) = &options.wav {
        save_wav(&samples, path)?;
    }
    if let Some(path) = &options.save {
        replace_file(path, &snes.save_data_at(0).unwrap())?;
    }
    if let Some(path) = &options.save_state {
        replace_file(path, &snes.save_state())?;
    }
    Ok(())
}

// Write to a new sibling and rename only after all bytes have reached storage.
// A failed or interrupted write preserves the previous battery save/snapshot.
fn replace_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("save path has no filename"))?;
    let temporary = path.with_file_name(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)?;
        std::fs::File::open(parent(path))?.sync_all()
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn save_wav(samples: &[i16], path: &Path) -> std::io::Result<()> {
    let bytes = u32::try_from(samples.len() * 2)
        .ok()
        .and_then(|n| n.checked_add(36))
        .ok_or_else(|| std::io::Error::other("WAV exceeds the RIFF size limit"))?
        - 36;
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    out.write_all(b"RIFF")?;
    out.write_all(&(bytes + 36).to_le_bytes())?;
    out.write_all(b"WAVEfmt ")?;
    out.write_all(&16u32.to_le_bytes())?;
    out.write_all(&1u16.to_le_bytes())?;
    out.write_all(&2u16.to_le_bytes())?;
    out.write_all(&snes::SAMPLE_HZ.to_le_bytes())?;
    out.write_all(&(snes::SAMPLE_HZ * 4).to_le_bytes())?;
    out.write_all(&4u16.to_le_bytes())?;
    out.write_all(&16u16.to_le_bytes())?;
    out.write_all(b"data")?;
    out.write_all(&bytes.to_le_bytes())?;
    for sample in samples {
        out.write_all(&sample.to_le_bytes())?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_media_require_consistent_arguments() {
        let parse = |extra: &[&str]| {
            Options::parse(["game.sfc", "1", "out.ppm"].into_iter().chain(extra.iter().copied()).map(String::from))
        };
        assert!(parse(&["--slot-b", "b.st"]).is_err());
        assert!(parse(&["--sgb", "game.gb", "--firmware", "other"]).is_err());
        assert!(parse(&["--slot-b", "b.st", "--sgb", "game.gb"]).is_err());
        let sgb = parse(&["--sgb", "game.gb"]).unwrap();
        assert_eq!(sgb.game(), Path::new("game.gb"));
        let slots = parse(&["--slot-b", "b.st", "--firmware", "sufami.rom"]).unwrap();
        assert_eq!(slots.game(), Path::new("game.sfc"));
    }

    #[test]
    fn super_game_boy_uses_the_handheld_game_for_media_and_protects_both_roms() {
        let dir = std::env::temp_dir().join(format!("sol-snes-sgb-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let mut bios = vec![0; 0x8000];
        bios[0x7fd5..0x7fd7].copy_from_slice(&[0x20, 0xe3]);
        bios[0x7ffd] = 0x80;
        fs::write(dir.join("bios.sfc"), bios).unwrap();
        fs::write(dir.join("game.gb"), vec![0; 0x8000]).unwrap();
        fs::write(dir.join("game.msu"), [0x1b]).unwrap();
        let path = |name| dir.join(name).display().to_string();
        let mut options = Options::parse([
            path("bios.sfc"), "1".into(), path("out.ppm"), "--sgb".into(), path("game.gb"),
        ]).unwrap();
        assert!(Paths::new(&options).is_ok());
        let machine = options.machine().unwrap();
        assert_eq!(machine.cartridge().mapper, snes::Mapper::SuperGameBoy);
        assert_eq!(machine.peek(0x2001), 0x1b);
        for name in ["bios.sfc", "game.gb", "game.msu"] {
            options.spc = Some((1, dir.join(name)));
            assert!(Paths::new(&options).is_err(), "{name}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sufami_both_slots_and_msu_files_are_protected_against_outputs() {
        let dir = std::env::temp_dir().join(format!("sol-snes-media-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let mut bios = vec![0; 256 * 1024];
        bios[..14].copy_from_slice(b"BANDAI SFC-ADX");
        bios[16..30].copy_from_slice(b"SFC-ADX BACKUP");
        fs::write(dir.join("bios.rom"), bios).unwrap();
        let mut cart = vec![0; 128 * 1024];
        cart[..14].copy_from_slice(b"BANDAI SFC-ADX");
        cart[0x36] = 1;
        cart[0x37] = 2;
        fs::write(dir.join("a.st"), &cart).unwrap();
        cart[0x37] = 3;
        fs::write(dir.join("b.st"), cart).unwrap();
        fs::write(dir.join("a.msu"), [0x73]).unwrap();
        fs::write(dir.join("a-2.pcm"), []).unwrap();
        let path = |name| dir.join(name).display().to_string();
        let mut options = Options::parse([
            path("a.st"), "1".into(), path("out.ppm"),
            "--firmware".into(), path("bios.rom"), "--slot-b".into(), path("b.st"),
        ]).unwrap();
        let mut paths = Paths::new(&options).unwrap();
        fs::write(&options.picture, []).unwrap();
        assert!(paths.output(&options.picture).is_err());
        let machine = options.machine().unwrap();
        assert_eq!(machine.sufami_ram_sizes(), Some([4096, 6144]));
        assert_eq!(machine.peek(0x2001), 0x73);
        for name in ["bios.rom", "a.st", "b.st", "a.msu", "a-2.pcm", "out.ppm"] {
            options.wav = Some(dir.join(name));
            assert!(Paths::new(&options).is_err(), "{name}");
        }
        #[cfg(unix)]
        {
            fs::hard_link(dir.join("b.st"), dir.join("other")).unwrap();
            options.wav = Some(dir.join("other"));
            assert!(Paths::new(&options).is_err());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn overlapping_presses_reach_both_pads_for_the_requested_frames() {
        let options = Options::parse(
            [
                "game.sfc",
                "100",
                "out.ppm",
                "--press",
                "a@10:20",
                "--press",
                "start@12",
                "--press",
                "2:left@10:2",
            ]
            .map(String::from),
        )
        .unwrap();
        assert_eq!(options.buttons(9), [0, 0]);
        assert_eq!(options.buttons(10), [snes::A, snes::LEFT]);
        assert_eq!(options.buttons(11), [snes::A, snes::LEFT]);
        assert_eq!(options.buttons(12), [snes::A | snes::START, 0]);
        assert_eq!(options.buttons(17), [snes::A | snes::START, 0]);
        assert_eq!(options.buttons(18), [snes::A, 0]);
        assert_eq!(options.buttons(30), [0, 0]);
        for invalid in ["a@0", "a@1:0", "a@4294967295", "foo@10", "3:a@10"] {
            assert!(parse_press(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn save_replacement_is_atomic_and_never_removes_a_file_it_did_not_create() {
        let root = std::env::temp_dir().join(format!("sol-snes-save-test-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("battery.srm");
        let temporary = root.join(format!(".battery.srm.{}.tmp", std::process::id()));
        std::fs::write(&path, b"previous save").unwrap();
        std::fs::write(&temporary, b"another writer").unwrap();
        assert_eq!(
            replace_file(&path, b"new save").unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"previous save");
        assert_eq!(std::fs::read(&temporary).unwrap(), b"another writer");
        std::fs::remove_file(&temporary).unwrap();
        replace_file(&path, b"new save").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new save");
        assert!(!temporary.exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}

fn save_picture(snes: &snes::Snes, path: &Path) -> std::io::Result<()> {
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    write!(out, "P6\n{} {}\n255\n", snes.width(), snes.height())?;
    for &pixel in snes.frame() {
        let rgb =
            [pixel & 31, pixel >> 5 & 31, pixel >> 10 & 31].map(|c| ((c << 3) | (c >> 2)) as u8);
        out.write_all(&rgb)?;
    }
    Ok(())
}

/// The CPU's counters and cycle samples, through Linux perf events (as
/// run-n64 has them).
#[cfg(target_arch = "arm")]
mod counters {
    const EVENTS: [(&str, u64); 6] = [
        ("cycles", 0x11),
        ("instructions", 0x08),
        ("L1I refills", 0x01),
        ("L1D refills", 0x03),
        ("L2D refills", 0x17),
        ("mispredicted branches", 0x10),
    ];

    /// Each thread's name and the counters opened on it.
    pub struct Counters(Vec<(String, Vec<i32>)>);

    fn syscall(number: usize, args: [usize; 6]) -> isize {
        let ret: isize;
        unsafe {
            core::arch::asm!("svc #0",
                in("r7") number,
                inlateout("r0") args[0] => ret,
                in("r1") args[1],
                in("r2") args[2],
                in("r3") args[3],
                in("r4") args[4],
                in("r5") args[5],
            );
        }
        ret
    }

    /// An event counted in user code of one thread, from now on.
    fn open(tid: usize, event: u64) -> Option<i32> {
        // perf_event_attr: type PERF_TYPE_RAW (4) and size (112), the
        // event, the kernel and hypervisor left out.
        let mut attr = [0u64; 14];
        attr[0] = 4 | 112 << 32;
        attr[1] = event;
        attr[5] = 1 << 5 | 1 << 6;
        let fd = syscall(364, [attr.as_ptr() as usize, tid, usize::MAX, usize::MAX, 0, 0]);
        (fd >= 0).then_some(fd as i32)
    }

    /// The threads there are: their ids and names.
    fn threads() -> Vec<(usize, String)> {
        let mut threads = Vec::new();
        for task in std::fs::read_dir("/proc/self/task").into_iter().flatten().flatten() {
            let Some(tid) = task.file_name().to_str().and_then(|t| t.parse().ok()) else { continue };
            let name = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default().trim().to_string();
            threads.push((tid, name));
        }
        threads
    }

    /// The pages of a sampler's ring buffer (a power of two).
    const PAGES: usize = 64;

    /// A thread's cycles sampled every 20000: the kernel writes where its
    /// code was into a ring buffer, emptied into counts by address.
    pub struct Sampler {
        pub name: String,
        ring: *mut u8,
        pub seen: std::collections::HashMap<u32, u32>,
    }

    pub fn samplers() -> Vec<Sampler> {
        let mut samplers = Vec::new();
        for (tid, name) in threads() {
            // Cycles (raw 0x11), a sample period, PERF_SAMPLE_IP.
            let mut attr = [0u64; 14];
            attr[0] = 4 | 112 << 32;
            attr[1] = 0x11;
            attr[2] = 20_000;
            attr[3] = 1;
            attr[5] = 1 << 5 | 1 << 6;
            let fd = syscall(364, [attr.as_ptr() as usize, tid, usize::MAX, usize::MAX, 0, 0]);
            if fd < 0 {
                continue;
            }
            // mmap2: the control page, then the buffer; shared, read and write.
            let ring = syscall(192, [0, (PAGES + 1) * 4096, 3, 1, fd as usize, 0]);
            if (-4096..0).contains(&ring) {
                continue;
            }
            samplers.push(Sampler { name, ring: ring as *mut u8, seen: Default::default() });
        }
        samplers
    }

    impl Sampler {
        /// Counts the samples written since, and gives their room back.
        pub fn drain(&mut self) {
            let size = (PAGES * 4096) as u64;
            unsafe {
                // data_head and data_tail, in the control page.
                let head = std::ptr::read_volatile(self.ring.add(1024) as *const u64);
                std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
                let mut tail = std::ptr::read_volatile(self.ring.add(1032) as *const u64);
                let data = self.ring.add(4096);
                let byte = |at: u64| *data.add((at % size) as usize);
                let word = |at: u64| u32::from_le_bytes(std::array::from_fn(|i| byte(at + i as u64)));
                while tail < head {
                    // The header: type, misc and size; a sample's address follows.
                    let (kind, len) = (word(tail), word(tail + 4) >> 16);
                    if kind == 9 {
                        *self.seen.entry(word(tail + 8)).or_default() += 1;
                    }
                    tail += u64::from(len.max(8));
                }
                std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
                std::ptr::write_volatile(self.ring.add(1032) as *mut u64, tail);
            }
        }
    }

    pub fn start() -> Counters {
        let opened = |tid: usize| EVENTS.iter().filter_map(|&(_, e)| open(tid, e)).collect();
        Counters(threads().into_iter().map(|(tid, name)| (name, opened(tid))).collect())
    }

    pub fn report(c: &Counters, frames: u32) {
        for (name, fds) in &c.0 {
            if fds.len() != EVENTS.len() {
                eprintln!("thread {name}: no counters");
                continue;
            }
            let counts: Vec<u64> = fds
                .iter()
                .map(|&fd| {
                    let mut v = 0u64;
                    syscall(3, [fd as usize, &mut v as *mut u64 as usize, 8, 0, 0, 0]);
                    v
                })
                .collect();
            let per = |i: usize| counts[i] as f64 / f64::from(frames.max(1)) / 1e6;
            let line: Vec<String> = EVENTS.iter().enumerate().map(|(i, (n, _))| format!("{n} {:.2}M", per(i))).collect();
            eprintln!("thread {name}, a frame: {}", line.join(", "));
        }
    }
}
