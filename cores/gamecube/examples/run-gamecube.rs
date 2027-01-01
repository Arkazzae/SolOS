//! Bounded, headless DOL diagnostics. File I/O belongs here, not in the core.

#[path = "support/demo.rs"]
mod demo;
#[path = "support/disc.rs"]
mod disc;

use gamecube::{GameCube, StopReason};
use std::{
    collections::VecDeque,
    env,
    error::Error,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Instant,
};

const USAGE: &str = "usage: run-gamecube [--inspect] [--trace] [--dump RAM] [--frame PPM] [--save-state FILE] [--load-state FILE] [--press BUTTON@FIELD[+FIELDS]]... [--card FILE] [--frame-every FIELDS] [--audio WAV] [--fill-threads N] [--jit] [--verify-jit] [--jit-survey] [--profile] <program.dol|game.rvz|game.iso|--demo> [instruction-budget]";

/// Fields a pressed button is held for, unless the press says (`a@120+30`).
const HOLD_FIELDS: u64 = 6;

/// The control stick pushed all the way, as bits above the buttons'.
const STICK_UP: u32 = 1 << 16;
const STICK_DOWN: u32 = 1 << 17;
const STICK_LEFT: u32 = 1 << 18;
const STICK_RIGHT: u32 = 1 << 19;

fn button(name: &str) -> Option<u32> {
    use gamecube::devices::*;
    Some(u32::from(match name {
        "a" => PAD_A,
        "b" => PAD_B,
        "x" => PAD_X,
        "y" => PAD_Y,
        "z" => PAD_Z,
        "l" => PAD_L,
        "r" => PAD_R,
        "start" => PAD_START,
        "up" => PAD_UP,
        "down" => PAD_DOWN,
        "left" => PAD_LEFT,
        "right" => PAD_RIGHT,
        "stick-up" => return Some(STICK_UP),
        "stick-down" => return Some(STICK_DOWN),
        "stick-left" => return Some(STICK_LEFT),
        "stick-right" => return Some(STICK_RIGHT),
        _ => return None,
    }))
}

/// Writes the audio DMA's output as a 32 kHz stereo WAV. The DMA's frames
/// hold the right sample first (as AX writes them); a WAV holds left first.
fn write_wav(path: &Path, samples: &[i16]) -> Result<(), Box<dyn Error>> {
    use std::io::Write;
    let data = (samples.len() / 2 * 4) as u32;
    let mut file = std::io::BufWriter::new(fs::File::create(path)?);
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + data).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    for value in [16u32, 1 | (2 << 16), 32_000, 32_000 * 4, 4 | (16 << 16)] {
        file.write_all(&value.to_le_bytes())?;
    }
    file.write_all(b"data")?;
    file.write_all(&data.to_le_bytes())?;
    for frame in samples.chunks_exact(2) {
        file.write_all(&frame[1].to_le_bytes())?;
        file.write_all(&frame[0].to_le_bytes())?;
    }
    Ok(())
}

/// Writes the VI's current picture as a PPM; false when there is none.
fn write_frame(machine: &GameCube, path: &Path) -> Result<bool, Box<dyn Error>> {
    let Some(frame) = machine.frame_rgb()? else { return Ok(false) };
    use std::io::Write;
    let mut file = std::io::BufWriter::new(fs::File::create(path)?);
    write!(file, "P6\n{} {}\n255\n", frame.width, frame.height)?;
    for pixel in frame.pixels {
        file.write_all(&[(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8])?;
    }
    Ok(true)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("run-gamecube: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let mut inspect = false;
    let mut trace = false;
    let mut dump: Option<PathBuf> = None;
    let mut save_state: Option<PathBuf> = None;
    let mut load_state: Option<PathBuf> = None;
    let mut frame_path: Option<PathBuf> = None;
    let mut presses: Vec<(u32, u64, u64)> = Vec::new();
    let mut card_path: Option<PathBuf> = None;
    let mut audio_path: Option<PathBuf> = None;
    let mut audio: Vec<i16> = Vec::new();
    let mut frame_every: u64 = 0;
    let mut fill_threads: Option<usize> = None;
    let (mut jit, mut verify_jit, mut jit_survey, mut profile) = (false, false, false, false);
    // Options may come before or after the image and the budget.
    let mut positional: Vec<OsString> = Vec::new();
    while let Some(arg) = args.next() {
        if arg == OsStr::new("--inspect") {
            inspect = true;
        } else if arg == OsStr::new("--trace") {
            trace = true;
        } else if arg == OsStr::new("--dump") {
            dump = Some(args.next().ok_or(USAGE)?.into());
        } else if arg == OsStr::new("--save-state") {
            save_state = Some(args.next().ok_or(USAGE)?.into());
        } else if arg == OsStr::new("--load-state") {
            load_state = Some(args.next().ok_or(USAGE)?.into());
        } else if arg == OsStr::new("--frame") {
            frame_path = Some(args.next().ok_or(USAGE)?.into());
        } else if arg == OsStr::new("--frame-every") {
            frame_every = args.next().ok_or(USAGE)?.to_str().ok_or(USAGE)?.parse()?;
        } else if arg == OsStr::new("--audio") {
            audio_path = Some(args.next().ok_or(USAGE)?.into());
        } else if arg == OsStr::new("--jit") {
            jit = true;
        } else if arg == OsStr::new("--verify-jit") {
            jit = true;
            verify_jit = true;
        } else if arg == OsStr::new("--jit-survey") {
            jit_survey = true;
        } else if arg == OsStr::new("--profile") {
            profile = true;
        } else if arg == OsStr::new("--fill-threads") {
            fill_threads = Some(args.next().ok_or(USAGE)?.to_str().ok_or(USAGE)?.parse()?);
        } else if arg == OsStr::new("--card") {
            card_path = Some(args.next().ok_or(USAGE)?.into());
        } else if arg == OsStr::new("--press") {
            let spec = args.next().ok_or(USAGE)?;
            let spec = spec.to_str().ok_or(USAGE)?;
            let (name, field) = spec.split_once('@').ok_or("--press takes BUTTON@FIELD[+FIELDS], such as a@120")?;
            let bit = button(name).ok_or("buttons: a b x y z l r start up down left right stick-up stick-down stick-left stick-right")?;
            let (field, hold) = field.split_once('+').map_or((field, None), |(at, hold)| (at, Some(hold)));
            let hold = hold.map_or(Ok(HOLD_FIELDS), str::parse)?;
            presses.push((bit, field.parse()?, hold));
        } else if arg == OsStr::new("--help") || arg == OsStr::new("-h") {
            println!(
                "{USAGE}\nDOL diagnostics or GameCube disc boot. RVZ/ISO are opened read-only.\nGraphics and device coverage are still incomplete; startup is not gameplay validation.\nDefault budget: 1000000 instructions (42 for --demo). --inspect only validates the input.\n--trace prints the last 32 instructions on a CPU fault. --dump saves current RAM.\n--press a@120 holds A for 6 fields from field 120; a@120+30 for 30.\n--card FILE puts the memory card FILE in slot A (a new, formatted 251-block card if FILE does not exist) and writes it back when the game saved.\n--frame-every N also writes the picture every N fields, to PPM-FIELD.ppm next to --frame.\n--audio WAV writes the sound the audio DMA played.\n--fill-threads N fills large draws on N threads (default: the cores, at most 4; the picture is the same).\n--jit runs translated blocks on ARM (32-bit and 64-bit) and Linux x86-64 with AVX2, FMA, MOVBE, BMI1/2 and LZCNT; --verify-jit checks each against the interpreter.\n--jit-survey steps the interpreter and counts the instructions the JIT has no translation for, and the floating-point ones it hands to the interpreter's FPU, by opcode (and extended opcode).\n--profile samples where the machine's thread is (interpreter, native blocks, devices, DSP, GX) every 100 us."
            );
            return Ok(ExitCode::SUCCESS);
        } else if arg.to_str().is_some_and(|arg| arg.starts_with("--") && arg != "--demo") {
            return Err(USAGE.into());
        } else {
            positional.push(arg);
        }
    }
    let mut positional = positional.into_iter();
    let input = positional.next().ok_or(USAGE)?;
    let is_demo = input == OsStr::new("--demo");
    let budget = match positional.next() {
        Some(value) => value
            .to_str()
            .ok_or("instruction budget must be a positive integer")?
            .parse::<u64>()?,
        None if is_demo => demo::STEPS,
        None => 1_000_000,
    };
    if budget == 0 || positional.next().is_some() {
        return Err(USAGE.into());
    }
    let path = Path::new(&input);
    if !is_demo {
        let source = fs::canonicalize(path)?;
        for output in [&dump, &save_state, &frame_path].into_iter().flatten() {
            if fs::canonicalize(output).ok().as_ref() == Some(&source) {
                return Err("a diagnostic output must not overwrite the input image".into());
            }
        }
    }
    let is_disc = path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        ["rvz", "iso", "gcm", "wia"]
            .iter()
            .any(|kind| ext.eq_ignore_ascii_case(kind))
    });
    let mut attached_disc = if is_disc {
        Some(disc::Disc::open(path)?)
    } else {
        None
    };
    let mut machine = if let Some(disc) = attached_disc.as_mut() {
        // Validates the header, program and FST before the apploader runs.
        disc.load_boot()?;
        println!(
            "disc.id={} disc.title={}",
            disc.info().id,
            disc.info().title
        );
        println!(
            "disc.dol=0x{:x} disc.fst=0x{:x} disc.size={}",
            disc.info().dol_offset,
            disc.info().fst_offset,
            disc.info().size
        );
        GameCube::boot_disc(&mut |offset, out| disc.read_at(offset, out).map_err(|_| ()))?
    } else {
        GameCube::from_dol(&if is_demo {
            demo::dol()
        } else {
            fs::read(path)?
        })?
    };
    // The card goes in before a state loads: as the machine keeps it across a load, the game sees
    // no change (inserted after, it was told the card had been taken out and put back).
    if let Some(path) = &card_path {
        let data = match fs::read(path) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => gamecube::card::format(gamecube::card::MBIT_251, 0),
            Err(error) => return Err(error.into()),
        };
        machine.set_memory_card(0, Some(data))?;
    }
    if let Some(path) = load_state {
        machine.load_state(&fs::read(path)?)?;
    }
    if let Some(threads) = fill_threads {
        machine.memory_mut().devices.gx.set_fill_threads(threads);
    }
    machine.jit.enabled = jit;
    machine.jit.verify = verify_jit;
    println!("entry=0x{:08x}", machine.cpu().pc);
    if inspect {
        println!("dol=valid");
        return Ok(ExitCode::SUCCESS);
    }
    // The sampler: counts of each phase, every 100 us until the run ends.
    let sampling = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(profile));
    let sampler = profile.then(|| {
        let sampling = sampling.clone();
        std::thread::spawn(move || {
            let mut counts = [0u64; gamecube::phase::NAMES.len()];
            while sampling.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_micros(100));
                counts[usize::from(gamecube::phase::PHASE.load(std::sync::atomic::Ordering::Relaxed))] += 1;
            }
            counts
        })
    });
    let start = Instant::now();
    let mut tail = VecDeque::with_capacity(32);
    let mut pad_field = u64::MAX;
    let (mut survey, mut survey_translated) = (std::collections::HashMap::<u32, u64>::new(), 0u64);
    let (mut survey_blocks, mut survey_run) = (0u64, 0u32);
    let mut survey_helped = std::collections::HashMap::<u32, u64>::new();
    let mut report = gamecube::RunReport {
        executed: 0,
        stop: StopReason::BudgetExhausted,
    };
    // Slices of instructions (`GameCube::run_slice`) end where what is looked after below may
    // have changed; with --trace each instruction is one, for its PC.
    while report.executed < budget {
        if trace {
            if tail.len() == 32 {
                tail.pop_front();
            }
            let pc = machine.cpu().pc;
            tail.push_back((pc, machine.memory().read_u32(pc).unwrap_or(0)));
        }
        if (!presses.is_empty() || frame_every != 0 || audio_path.is_some())
            && machine.memory().devices.fields != pad_field
        {
            let field = machine.memory().devices.fields;
            pad_field = field;
            if audio_path.is_some() {
                audio.extend(machine.memory_mut().devices.take_audio());
            }
            if frame_every != 0 && field % frame_every == 0
                && let Some(path) = &frame_path
            {
                let mut name = path.clone().into_os_string();
                name.push(format!("-{field:05}.ppm"));
                write_frame(&machine, Path::new(&name))?;
            }
            let held = presses
                .iter()
                .filter(|&&(_, at, hold)| (at..at + hold).contains(&field))
                .fold(0, |bits, &(bit, _, _)| bits | bit);
            let pad = &mut machine.memory_mut().devices.pad;
            pad.buttons = held as u16;
            pad.stick_x = if held & STICK_LEFT != 0 { 0x20 } else if held & STICK_RIGHT != 0 { 0xe0 } else { 0x80 };
            pad.stick_y = if held & STICK_DOWN != 0 { 0x20 } else if held & STICK_UP != 0 { 0xe0 } else { 0x80 };
        }
        let (ran, result) = if trace || jit_survey {
            if jit_survey {
                let word = machine.memory().read_u32(machine.cpu().pc).unwrap_or(0);
                if gamecube::jit::translated(word) {
                    survey_translated += 1;
                    if gamecube::jit::helped(word) {
                        let op = word >> 26;
                        let key = if matches!(op, 4 | 59 | 63) { op << 16 | ((word >> 1) & 1023) } else { op << 16 | 0xffff };
                        *survey_helped.entry(key).or_insert(0u64) += 1;
                    }
                    // A block starts after a branch, an untranslated instruction or 64 others.
                    if survey_run == 0 {
                        survey_blocks += 1;
                    }
                    survey_run = if gamecube::jit::ends(word) || survey_run == 63 { 0 } else { survey_run + 1 };
                } else {
                    survey_run = 0;
                    let op = word >> 26;
                    let xo = (word >> 1) & 1023;
                    let spr = (((word >> 16) & 31) | ((word >> 6) & 0x3e0)) as u32;
                    let key = if op == 31 && matches!(xo, 339 | 467) {
                        op << 22 | xo << 12 | (spr & 0xfff)
                    } else if matches!(op, 4 | 19 | 31 | 59 | 63) {
                        op << 16 | xo
                    } else {
                        op << 16 | 0xffff
                    };
                    *survey.entry(key).or_insert(0u64) += 1;
                }
            }
            let result = machine.step();
            (u64::from(result.is_ok()), result)
        } else {
            machine.run_slice(budget - report.executed)
        };
        report.executed += ran;
        if let Err(error) = result {
            report.stop = StopReason::CpuFault(error);
            break;
        }
        let text = machine.memory_mut().devices.take_debug_output();
        if !text.is_empty() {
            use std::io::Write;
            std::io::stderr().write_all(&text)?;
        }
        if let Some(request) = machine.memory_mut().devices.take_disc_request() {
            let mut data = vec![0; request.length];
            let result = attached_disc
                .as_mut()
                .ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::NotFound, "no disc attached")
                })
                .and_then(|disc| disc.read_at(request.offset, &mut data));
            if let Err(error) = &result {
                eprintln!("DVD read at {:#x}: {error}", request.offset);
            }
            machine.cpu_mut().reservation = None;
            machine
                .memory_mut()
                .complete_disc_read(&request, result.map(|()| data.as_slice()).map_err(|_| ()))?;
        }
        // The drive's audio stream, read ahead; a failed read leaves it silent.
        if let Some((offset, length)) = machine.memory_mut().devices.take_stream_request() {
            let mut data = vec![0; length];
            if let Some(disc) = attached_disc.as_mut()
                && disc.read_at(offset, &mut data).is_ok()
            {
                machine.memory_mut().devices.complete_stream_read(offset, &data);
            } else {
                machine.memory_mut().devices.complete_stream_read(offset, &[]);
            }
        }
    }
    println!("host.seconds={:.6}", start.elapsed().as_secs_f64());
    if let Some(sampler) = sampler {
        sampling.store(false, std::sync::atomic::Ordering::Relaxed);
        let counts = sampler.join().unwrap_or_default();
        let total = counts.iter().sum::<u64>().max(1);
        let shares: Vec<String> = counts
            .iter()
            .zip(gamecube::phase::NAMES)
            .map(|(&count, name)| format!("{name} {:.1}%", 100.0 * count as f64 / total as f64))
            .collect();
        println!("profile.samples={total} {}", shares.join(", "));
    }
    if jit_survey {
        let untranslated: u64 = survey.values().sum();
        let total = (survey_translated + untranslated).max(1);
        println!(
            "jit.translated={survey_translated} ({:.1}%) in {survey_blocks} blocks of {:.1} on average",
            100.0 * survey_translated as f64 / total as f64,
            survey_translated as f64 / survey_blocks.max(1) as f64
        );
        let mut keys: Vec<_> = survey.into_iter().collect();
        keys.sort_by_key(|&(key, count)| (std::cmp::Reverse(count), key));
        for (key, count) in keys.into_iter().take(40) {
            let desc = if key >> 22 == 31 {
                let xo = (key >> 12) & 0x3ff;
                let spr = key & 0xfff;
                format!("op31/{xo} spr={spr}")
            } else {
                let xo = if key & 0xffff == 0xffff { String::new() } else { format!("/{}", key & 0xffff) };
                format!("op{}{xo}", key >> 16)
            };
            println!("jit.untranslated {desc} {count} ({:.2}%)", 100.0 * count as f64 / total as f64);
        }
        let mut helped: Vec<_> = survey_helped.into_iter().collect();
        helped.sort_by_key(|&(key, count)| (std::cmp::Reverse(count), key));
        for (key, count) in helped.into_iter().take(20) {
            let xo = if key & 0xffff == 0xffff { String::new() } else { format!("/{}", key & 0xffff) };
            println!("jit.helped op{}{xo} {count} ({:.2}%)", key >> 16, 100.0 * count as f64 / total as f64);
        }
    }
    if let Some(path) = &audio_path {
        audio.extend(machine.memory_mut().devices.take_audio());
        write_wav(path, &audio)?;
        println!("audio.samples={} audio.peak={}", audio.len() / 2, audio.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0));
    }
    if let Some(path) = &card_path
        && machine.take_memory_card_changed(0)
    {
        fs::write(path, machine.memory_card(0).unwrap_or_default())?;
        println!("card.saved={}", path.display());
    }
    if let Some(path) = dump {
        fs::write(path, machine.memory().ram())?;
    }
    if let Some(path) = save_state {
        fs::write(path, machine.save_state())?;
    }
    if let Some(path) = frame_path
        && !write_frame(&machine, &path)?
    {
        println!("frame=unconfigured");
    }
    println!("instructions={}", report.executed);
    if machine.jit.enabled {
        println!("jit.stats={:?}", machine.jit.stats);
    }
    println!(
        "video.fields={} gx.stats={:?}",
        machine.memory().devices.fields,
        machine.memory().devices.gx.stats
    );
    let devices = &machine.memory().devices;
    let (top, bottom) = devices.xfb_fields();
    println!(
        "vi.xfb=0x{top:08x}/0x{bottom:08x} vi.size={}x{} vi.stride={} vi.interlaced={} copy.dest=0x{:08x}",
        devices.xfb_width(),
        devices.xfb_height(),
        devices.xfb_stride(),
        devices.interlaced(),
        devices.gx.bp[0x4b] << 5
    );
    for diagnostic in machine.memory().devices.dsp.diagnostics() {
        eprintln!("DSP: {diagnostic:?}");
    }
    println!("pc=0x{:08x}", machine.cpu().pc);
    println!(
        "msr=0x{:08x} dec=0x{:08x} tb={}",
        machine.cpu().msr,
        machine.cpu().spr[22],
        machine.cpu().time_base
    );
    println!(
        "irq.pi=0x{:08x} irq.mask=0x{:08x} pe.control=0x{:04x} pe.token=0x{:04x} gx.finish={} gx.token_irq={}",
        machine.memory().read_u32(0xcc00_3000)?,
        machine.memory().read_u32(0xcc00_3004)?,
        machine.memory().read_u16(0xcc00_100a)?,
        machine.memory().read_u16(0xcc00_100e)?,
        machine.memory().devices.gx.draw_done,
        machine.memory().devices.gx.token_interrupt
    );
    // The graphics FIFO: CP status and control, then base, end, watermarks, distance, write, read and
    // breakpoint pointers; the PI's FIFO base, end and write pointer.
    let cp = |offset: u32| machine.memory().read_u16(0xcc00_0000 + offset).unwrap_or(0);
    let pointer = |offset: u32| u32::from(cp(offset)) | u32::from(cp(offset + 2)) << 16;
    println!(
        "cp.status=0x{:04x} cp.control=0x{:04x} cp.fifo={}",
        cp(0),
        cp(2),
        (0x20..0x40).step_by(4).map(|offset| format!("{:08x}", pointer(offset))).collect::<Vec<_>>().join("/")
    );
    println!(
        "pi.fifo={:08x}/{:08x}/{:08x}",
        machine.memory().read_u32(0xcc00_300c)?,
        machine.memory().read_u32(0xcc00_3010)?,
        machine.memory().read_u32(0xcc00_3014)?
    );
    println!(
        "lr=0x{:08x} ctr=0x{:08x} cr=0x{:08x} xer=0x{:08x}",
        machine.cpu().lr,
        machine.cpu().ctr,
        machine.cpu().cr,
        machine.cpu().xer
    );
    for (row, registers) in machine.cpu().gpr.chunks(4).enumerate() {
        println!(
            "r{:02}=0x{:08x} r{:02}=0x{:08x} r{:02}=0x{:08x} r{:02}=0x{:08x}",
            row * 4,
            registers[0],
            row * 4 + 1,
            registers[1],
            row * 4 + 2,
            registers[2],
            row * 4 + 3,
            registers[3]
        );
    }
    if trace {
        for (pc, word) in tail {
            eprintln!("trace {pc:08x}: {word:08x}");
        }
    }
    match report.stop {
        StopReason::CpuFault(error) => {
            println!("stop=cpu_fault");
            eprintln!("{error}");
            return Ok(ExitCode::FAILURE);
        }
        StopReason::BudgetExhausted => println!("stop=budget_exhausted"),
    }
    if is_demo && report.executed >= demo::STEPS {
        let sum = machine.memory().read_u32(demo::RESULT)?;
        let status = machine.memory().read_u32(demo::RESULT + 4)?;
        println!("demo.sum={sum} demo.status={status}");
        let passed = sum == 55 && status == 1;
        println!("demo.check={}", if passed { "passed" } else { "failed" });
        if !passed {
            return Ok(ExitCode::FAILURE);
        }
    } else if is_demo {
        println!("demo.check=incomplete");
    }
    Ok(ExitCode::SUCCESS)
}
