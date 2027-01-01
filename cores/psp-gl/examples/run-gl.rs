//! run-psp with the GE's clear-mode fills drawn by a GPU (docs/psp.md, the GPU path):
//! the same flags, so a capture of this runner and of `run-psp` must match byte for byte.
//!
//!     run-gl [--gbm | --fbdev | --surfaceless] <run-psp's flags> <program> [budget]

#[path = "../../psp/examples/support/session.rs"]
mod session;

use psp::host::{console_crypto_host, iso, storage_fs};
use psp::{Psp, StopReason};
use psp_gl::context::Kind;
use std::{env, error::Error, ffi::OsStr, fs, process::ExitCode};

const DEFAULT_BUDGET: u64 = 1_000_000;
const USAGE: &str = "usage: run-gl [--gbm|--fbdev|--surfaceless] [--no-jit] [--diagnostics] [--calls N] [--capture-frames DIRECTORY] [--capture-interval-ms N] [--capture-limit N] [--input-script FILE] [--savedata-console] [--message-console] [--host-dialogs] [--memory-stick DIRECTORY] <program.elf|EBOOT.PBP|game.iso> [instruction-budget]";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("run-gl: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let mut input = args.next().ok_or(USAGE)?;
    let mut kind = Kind::Surfaceless;
    let mut no_jit = false;
    let mut diagnostics = false;
    let mut calls = 16;
    let mut input_script = None;
    let mut dialogs = session::Dialogs::default();
    let mut capture = session::CaptureOptions {
        interval_us: 250_000,
        max_frames: 600,
        ..Default::default()
    };
    let mut memory_stick = std::path::PathBuf::from("target/psp-memory-stick");
    loop {
        if input == OsStr::new("--help") || input == OsStr::new("-h") {
            println!("{USAGE}");
            println!("--gbm is a board's render node, --fbdev its display, --surfaceless (the default) Mesa without either");
            return Ok(());
        }
        if input == OsStr::new("--gbm") {
            kind = Kind::Gbm;
        } else if input == OsStr::new("--fbdev") {
            kind = Kind::Fbdev;
        } else if input == OsStr::new("--surfaceless") {
            kind = Kind::Surfaceless;
        } else if input == OsStr::new("--no-jit") {
            no_jit = true;
        } else if input == OsStr::new("--diagnostics") {
            diagnostics = true;
        } else if input == OsStr::new("--calls") {
            calls = args
                .next()
                .ok_or("missing call count")?
                .to_str()
                .and_then(|n| n.parse().ok())
                .ok_or("bad call count")?;
        } else if input == OsStr::new("--message-console") {
            dialogs.message_console = true;
        } else if input == OsStr::new("--savedata-console") {
            dialogs.console = true;
        } else if input == OsStr::new("--host-dialogs") {
            dialogs.host = Some(Default::default());
        } else if input == OsStr::new("--memory-stick") {
            memory_stick = args.next().ok_or("missing memory stick directory")?.into();
        } else if input == OsStr::new("--capture-frames") {
            capture.frames = Some(args.next().ok_or("missing frame directory")?.into());
        } else if input == OsStr::new("--input-script") {
            input_script = Some(std::path::PathBuf::from(
                args.next().ok_or("missing input script")?,
            ));
        } else if input == OsStr::new("--capture-interval-ms") {
            capture.interval_us = args
                .next()
                .ok_or("missing capture interval")?
                .to_str()
                .ok_or("capture interval must be milliseconds")?
                .parse::<u64>()?
                .checked_mul(1000)
                .filter(|value| *value != 0)
                .ok_or("invalid capture interval")?;
        } else if input == OsStr::new("--capture-limit") {
            capture.max_frames = args
                .next()
                .ok_or("missing capture limit")?
                .to_str()
                .ok_or("capture limit must be a positive integer")?
                .parse()?;
            if capture.max_frames == 0 {
                return Err("capture limit must be positive".into());
            }
        } else {
            break;
        }
        input = args.next().ok_or(USAGE)?;
    }
    let budget = match args.next() {
        Some(value) => value
            .to_str()
            .ok_or("budget must be an integer")?
            .parse::<u64>()?,
        None => DEFAULT_BUDGET,
    };
    if budget == 0 || args.next().is_some() {
        return Err("expected a positive instruction budget and no extra arguments".into());
    }
    let mut filesystem = None;
    let bytes = {
        let mut file = fs::File::open(&input)?;
        let program = iso::read_program(&mut file)?;
        println!("source={} bytes={}", program.source, program.bytes.len());
        if program.source.starts_with("PSP_GAME/") {
            filesystem = Some(Box::new(storage_fs::GameFs::open(&input, &memory_stick)?)
                as Box<dyn psp::io::FileSystem>);
        }
        program.bytes
    };
    let mut psp = Psp::boot_elf(&bytes)?;
    psp.set_jit(!no_jit);
    if let Some(filesystem) = filesystem {
        psp.attach_filesystem(filesystem)?;
        let stick = memory_stick.canonicalize()?;
        let mut name = stick
            .file_name()
            .ok_or("Memory Stick root needs a parent for console identity")?
            .to_os_string();
        name.push(".console-key");
        let identity = stick.with_file_name(name);
        psp.attach_console_crypto(Box::new(console_crypto_host::ConsoleCryptoHost::open(
            &stick, identity,
        )?))?;
    }
    // No own ATRAC, MP3 or H.264 decoder yet: music is silent and movies are black.
    psp.attach_atrac_decoder(Box::new(psp::codecs::Codecs))?;
    psp.attach_mpeg_decoder(Box::new(psp::codecs::Codecs))?;
    psp.attach_mp3_decoder(Box::new(psp::codecs::Codecs))?;
    let start = psp.cpu().pc;
    if let Some(path) = input_script {
        session::load_input(&mut psp, &path)?;
    }
    if dialogs.host.is_some() {
        // As the game host does: the game runs on under a dialog, answered once a frame.
        psp.set_pause_for_dialogs(false);
    }
    // The GPU takes the GE's clear draws from here on, on this thread, where its
    // context stays current.
    let renderer = psp_gl::GlRenderer::open(kind)?;
    psp.set_ge_renderer(Some(Box::new(renderer)));
    // Measured boards draw small sprites faster with the rows than with the draws a
    // renderer takes (docs/psp.md), so a floor that leaves a dialog's glyphs to the
    // rows goes in unless the shell named its own.
    if env::var_os("PSP_GPU_SPRITE_PX").is_none() {
        psp::ge::set_gpu_sprite_floor(4096);
    }
    let result = session::run_with_dialogs(&mut psp, budget, capture, &mut dialogs);
    if diagnostics && result.is_ok() {
        dump_diagnostics(&psp, calls);
    }
    let result = result.map_err(|error| {
        dump_diagnostics(&psp, calls);
        format!(
            "{error}; PC={:#010x}, completed={}",
            psp.cpu().pc,
            psp.instructions()
        )
    })?;
    if let Some(kernel) = psp.kernel() {
        // The console's own time at the end of the run, to divide by the wall time.
        println!("virtual_time_us={}", kernel.clock_us);
    }
    if env::var_os("PSP_GE_STATES").is_some()
        && let Some(kernel) = psp.kernel()
    {
        // Where the GE's time went, by way of drawing (calls, pixels, milliseconds),
        // the dearest first; the GPU's draws carry a [gpu] mark.
        let mut states: Vec<_> = kernel.ge.state_stats.iter().collect();
        states.sort_by_key(|(_, (_, _, nanos))| std::cmp::Reverse(*nanos));
        for (signature, (calls, pixels, nanos)) in states.into_iter().take(14) {
            println!("ge-state {:>8} ms {:>6} calls {:>11} px  {signature}", nanos / 1_000_000, calls, pixels);
        }
    }
    println!(
        "entry={start:#010x} PC={:#010x} instructions={} stop={:?}",
        psp.cpu().pc,
        result.instructions,
        result.reason
    );
    if let StopReason::Syscall { code } = result.reason {
        return Err(format!("PSP SYSCALL {code:#x} requires kernel/HLE support").into());
    }
    Ok(())
}

fn dump_diagnostics(psp: &Psp, calls: usize) {
    if let Some(kernel) = psp.kernel() {
        if let Some(error) = &kernel.last_module_error {
            eprintln!("module load: {error}");
        }
        if !kernel.io.tty().is_empty() {
            eprintln!(
                "guest output:\n{}",
                String::from_utf8_lossy(kernel.io.tty())
            );
        }
        for call in kernel.calls().iter().rev().take(calls).rev() {
            eprintln!(
                "HLE thread={} {} NID={:#010x} args={:08x?} result={:#010x}",
                call.thread, call.library, call.nid, call.args, call.result
            );
        }
        let mut counts: Vec<_> = kernel.call_counts().iter().collect();
        counts.sort_by(|a, b| b.1.cmp(a.1));
        for ((library, nid), count) in counts.iter().take(calls.min(32)) {
            eprintln!("HLE count={count} {library} NID={nid:#010x}");
        }
        eprintln!("GE stats: {:?}", kernel.ge.stats());
        eprintln!("clock_us={}", kernel.clock_us);
    }
}
