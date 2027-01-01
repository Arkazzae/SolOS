//! Headless PSP execution with optional user HLE, persistent saves and frame export.
//! `--no-jit` runs the interpreter alone, so the two can be compared instruction for instruction.

use psp::host::{console_crypto_host, iso, storage_fs};
use psp::{Psp, StopReason};
use std::{env, error::Error, ffi::OsStr, fs, process::ExitCode};

#[path = "support/session.rs"]
mod session;

const DEFAULT_BUDGET: u64 = 1_000_000;
const RESULT_ADDRESS: u32 = 0x0880_5000;
const USAGE: &str = "usage: run-psp [--hle] [--boot] [--diagnostics] [--calls N] [--no-jit] [--frame out.ppm] [--capture-frames DIRECTORY] [--capture-interval-ms N] [--capture-limit N] [--audio out.wav] [--input-script FILE] [--savedata-console] [--message-console] [--host-dialogs] [--memory-stick DIRECTORY] [--sp ADDRESS] [--gp ADDRESS] <program.elf|EBOOT.PBP|game.iso|--demo> [instruction-budget]";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("run-psp: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let mut input = args.next().ok_or(USAGE)?;
    let mut boot = false;
    let mut hle = false;
    let mut no_jit = false;
    let mut diagnostics = false;
    let mut calls = 16;
    let mut frame_path = None;
    let mut input_script = None;
    let mut dialogs = session::Dialogs::default();
    let mut capture = session::CaptureOptions {
        interval_us: 250_000,
        max_frames: 600,
        ..Default::default()
    };
    let mut memory_stick = std::path::PathBuf::from("target/psp-memory-stick");
    let mut stack = None;
    let mut gp = None;
    loop {
        if input == OsStr::new("--help") || input == OsStr::new("-h") {
            println!("{USAGE}");
            println!("--boot explicitly selects the diagnostic BOOT.BIN inside an ISO");
            println!(
                "--sp/--gp initialize host-supplied registers; they do not create a PSP runtime"
            );
            return Ok(());
        }
        if input == OsStr::new("--boot") {
            boot = true;
        } else if input == OsStr::new("--no-jit") {
            no_jit = true;
        } else if input == OsStr::new("--diagnostics") {
            diagnostics = true;
        } else if input == OsStr::new("--calls") {
            // How many of the kernel's last HLE calls (it keeps 256) the diagnostics print.
            calls = args.next().ok_or("missing call count")?.to_str().and_then(|n| n.parse().ok()).ok_or("bad call count")?;
        } else if input == OsStr::new("--hle") {
            hle = true;
        } else if input == OsStr::new("--message-console") {
            dialogs.message_console = true;
        } else if input == OsStr::new("--savedata-console") {
            dialogs.console = true;
        } else if input == OsStr::new("--host-dialogs") {
            dialogs.host = Some(Default::default());
        } else if input == OsStr::new("--memory-stick") {
            memory_stick = args.next().ok_or("missing memory stick directory")?.into();
        } else if input == OsStr::new("--frame") {
            frame_path = Some(args.next().ok_or("missing frame output path")?);
        } else if input == OsStr::new("--capture-frames") {
            capture.frames = Some(args.next().ok_or("missing frame directory")?.into());
        } else if input == OsStr::new("--audio") {
            capture.audio = Some(args.next().ok_or("missing WAV output path")?.into());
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
        } else if input == OsStr::new("--sp") || input == OsStr::new("--gp") {
            let value = args.next().ok_or("missing register address")?;
            let value = value
                .to_str()
                .ok_or("register address must be an integer")?;
            let value = if let Some(hex) = value.strip_prefix("0x") {
                u32::from_str_radix(hex, 16)?
            } else {
                value.parse::<u32>()?
            };
            if input == OsStr::new("--sp") {
                stack = Some(value);
            } else {
                gp = Some(value);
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
    if !hle
        && (dialogs.console
            || dialogs.message_console
            || input_script.is_some()
            || capture.frames.is_some()
            || capture.audio.is_some())
    {
        return Err("input playback and LCD/audio capture need --hle".into());
    }
    let demo = input == OsStr::new("--demo");
    if demo && boot {
        return Err("--boot needs an ISO image".into());
    }
    let mut filesystem = None;
    let bytes = if demo {
        demo_elf()
    } else {
        let mut file = fs::File::open(&input)?;
        let program = if boot {
            iso::read_boot_program(&mut file)?
        } else {
            iso::read_program(&mut file)?
        };
        println!("source={} bytes={}", program.source, program.bytes.len());
        if hle && program.source.starts_with("PSP_GAME/") {
            filesystem = Some(Box::new(storage_fs::GameFs::open(&input, &memory_stick)?)
                as Box<dyn psp::io::FileSystem>);
        }
        program.bytes
    };
    let mut psp = if hle {
        Psp::boot_elf(&bytes)?
    } else {
        Psp::with_elf(&bytes)?
    };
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
    if hle {
        // No own ATRAC, MP3 or H.264 decoder yet: music is silent and movies are black.
        psp.attach_atrac_decoder(Box::new(psp::codecs::Codecs))?;
        psp.attach_mpeg_decoder(Box::new(psp::codecs::Codecs))?;
        psp.attach_mp3_decoder(Box::new(psp::codecs::Codecs))?;
    }
    if let Some(address) = stack {
        if address & 15 != 0 {
            return Err("stack pointer must be aligned to 16 bytes".into());
        }
        psp.memory().check_range(address, 16)?;
        psp.cpu_mut().r[29] = address;
    }
    if let Some(address) = gp {
        psp.cpu_mut().r[28] = address;
    }
    let start = psp.cpu().pc;
    if let Some(path) = input_script {
        session::load_input(&mut psp, &path)?;
    }
    if dialogs.host.is_some() {
        // As the game host does: the game runs on under a dialog, answered once a frame.
        psp.set_pause_for_dialogs(false);
    }
    let recording_audio = capture.audio.is_some();
    sampler::start();
    let result = session::run_with_dialogs(&mut psp, budget, capture, &mut dialogs);
    sampler::finish();
    if recording_audio
        && let Some(kernel) = psp.kernel()
        && kernel.audio.stats().dropped_host_frames != 0
    {
        eprintln!(
            "WAV capture: {} host frames were dropped during long virtual-time jumps",
            kernel.audio.stats().dropped_host_frames
        );
    }
    if let Some(path) = frame_path {
        match dialogs.frame(&mut psp)? {
            Some(frame) => {
                let mut ppm = format!("P6\n{} {}\n255\n", frame.width, frame.height).into_bytes();
                for pixel in frame.rgba.chunks_exact(4) {
                    ppm.extend_from_slice(&pixel[..3]);
                }
                fs::write(&path, ppm)?;
                println!("frame={}", path.to_string_lossy());
            }
            None => eprintln!("no display framebuffer has been configured yet"),
        }
    }
    if diagnostics && result.is_ok() {
        dump_diagnostics(&psp, calls);
    }
    let result = result.map_err(|error| {
        dump_diagnostics(&psp, calls);
        let mut argument = Vec::new();
        for offset in 0..256 {
            match psp.memory().read_u8(psp.cpu().r[4].wrapping_add(offset)) {
                Ok(0) => {
                    if !argument.is_empty() {
                        eprintln!("a0 text: {}", String::from_utf8_lossy(&argument));
                    }
                    break;
                }
                Ok(byte) if byte.is_ascii_graphic() || byte == b' ' => argument.push(byte),
                _ => break,
            }
        }
        format!(
            "{error}; PC={:#010x}, completed={}, args={:08x?}",
            psp.cpu().pc,
            psp.instructions(),
            &psp.cpu().r[4..10]
        )
    })?;
    if let Some(kernel) = psp.kernel() {
        // The console's own time at the end of the run, to divide by the wall time.
        println!("virtual_time_us={}", kernel.clock_us);
    }
    if let Ok(range) = env::var("PSP_WORDS") {
        // `ADDRESS:COUNT` (hex address, decimal words): guest memory as MIPS words, for a disassembler.
        if let Some((address, count)) = range.split_once(':')
            && let (Ok(address), Ok(count)) = (u32::from_str_radix(address, 16), count.parse::<u32>())
        {
            for index in 0..count {
                let at = address.wrapping_add(index * 4);
                if let Ok(word) = psp.memory().read_u32(at) {
                    println!("word {at:08x} {word:08x}");
                }
            }
        }
    }
    if env::var_os("PSP_GE_STATES").is_some()
        && let Some(kernel) = psp.kernel()
    {
        // Where the GE's time went, by way of drawing (calls, pixels, milliseconds), the dearest first.
        let mut states: Vec<_> = kernel.ge.state_stats.iter().collect();
        states.sort_by_key(|(_, (_, _, nanos))| std::cmp::Reverse(*nanos));
        for (signature, (calls, pixels, nanos)) in states.into_iter().take(14) {
            println!("ge-state {:>8} ms {:>6} calls {:>11} px  {}", nanos / 1_000_000, calls, pixels, signature);
        }
    }
    if env::var_os("PSP_REGISTERS").is_some() {
        // Every register at the end of the run, to compare the JIT with the interpreter.
        let cpu = psp.cpu();
        let registers: Vec<String> = cpu.r.iter().map(|r| format!("{r:08x}")).collect();
        println!("registers pc={:08x} hi={:08x} lo={:08x} r={}", cpu.pc, cpu.hi, cpu.lo, registers.join(","));
    }
    println!(
        "entry={start:#010x} PC={:#010x} instructions={} stop={:?}",
        psp.cpu().pc,
        result.instructions,
        result.reason
    );
    println!(
        "v0={:#010x} v1={:#010x} HI={:#010x} LO={:#010x}",
        psp.cpu().r[2],
        psp.cpu().r[3],
        psp.cpu().hi,
        psp.cpu().lo
    );
    if let StopReason::Syscall { code } = result.reason {
        return Err(format!("PSP SYSCALL {code:#x} requires kernel/HLE support").into());
    }
    if demo {
        let value = psp.memory().read_u32(RESULT_ADDRESS)?;
        if result.reason != (StopReason::Break { code: 0 }) || value != 55 {
            return Err(
                format!("demo did not finish: expected BREAK and sum=55, read {value}").into(),
            );
        }
        println!("demo: sum(1..=10) = {value}, RAM[{RESULT_ADDRESS:#010x}] = {value}");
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
        // The calls made most since boot: a game that loops waiting for something shows it here.
        let mut counts: Vec<_> = kernel.call_counts().iter().collect();
        counts.sort_by(|a, b| b.1.cmp(a.1));
        for ((library, nid), count) in counts.iter().take(calls.min(32)) {
            eprintln!("HLE count={count} {library} NID={nid:#010x}");
        }
        for thread in kernel.threads() {
            eprintln!(
                "thread={} name={:?} entry={:#010x} state={:?}",
                thread.id, thread.name, thread.entry, thread.state
            );
        }
        eprintln!("GE stats: {:?}", kernel.ge.stats());
        eprintln!("Audio stats: {:?}", kernel.audio.stats());
        eprintln!("SAS stats: {:?}", kernel.sas.stats());
    }
    if let Some(kernel) = psp.kernel() {
        eprintln!(
            "clock_us={} current_thread={} utility_modules={:?}",
            kernel.clock_us,
            kernel.current_thread(),
            kernel.utility_modules.loaded().collect::<Vec<_>>()
        );
        for thread in kernel.threads() {
            let pc = if thread.id == kernel.current_thread() {
                psp.cpu().pc
            } else {
                thread.cpu.pc
            };
            eprintln!(
                "context thread={} PC={pc:#010x} wait={:?}",
                thread.id, thread.callback_wait
            );
        }
    }
}

/// An original, tiny fixed-address ELF. No PSP SDK or downloaded ROM needed.
fn demo_elf() -> Vec<u8> {
    let code: [u32; 10] = [
        0x3c08_0880, // lui   t0, 0x0880
        0x3508_5000, // ori   t0, t0, 0x5000
        0x2409_000a, // addiu t1, zero, 10
        0x2402_0000, // addiu v0, zero, 0
        0x0049_1021, // loop: addu v0, v0, t1
        0x2529_ffff, // addiu t1, t1, -1
        0x1520_fffd, // bne   t1, zero, loop
        0x0000_0000, // nop   (delay slot)
        0xad02_0000, // sw    v0, 0(t0)
        0x0000_000d, // break 0
    ];
    let mut elf = vec![0; 0x100 + code.len() * 4];
    elf[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    for (offset, value) in [(16, 2u16), (18, 8), (40, 52), (42, 32), (44, 1)] {
        elf[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    for (offset, value) in [
        (20, 1u32),
        (24, 0x0880_4000),
        (28, 52),
        (52, 1), // PT_LOAD
        (56, 0x100),
        (60, 0x0880_4000),
        (64, 0x0880_4000),
        (68, (code.len() * 4) as u32),
        (72, 0x1004), // Includes zeroed data at RESULT_ADDRESS.
        (76, 7),
        (80, 0x100),
    ] {
        elf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    for (index, instruction) in code.iter().enumerate() {
        let offset = 0x100 + index * 4;
        elf[offset..offset + 4].copy_from_slice(&instruction.to_le_bytes());
    }
    elf
}

/// A sampling profiler, off unless `PSP_SAMPLES=FILE` is set: SIGPROF every millisecond of CPU time
/// records the interrupted PC and LR of whichever thread took it, and the file gets one
/// `pc lr` line per sample (hex) after a `base` line with where the executable was loaded, for
/// `llvm-symbolizer`. A PIE's slide is that base. `FILE.maps` keeps /proc/self/maps.
mod sampler {
    use std::sync::atomic::{AtomicUsize, Ordering};
    const MOST: usize = 1 << 21;
    static PCS: [AtomicUsize; MOST] = [const { AtomicUsize::new(0) }; MOST];
    static LRS: [AtomicUsize; MOST] = [const { AtomicUsize::new(0) }; MOST];
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    static ON: AtomicUsize = AtomicUsize::new(0);
    #[repr(C)]
    struct TimeVal {
        sec: isize,
        usec: isize,
    }
    #[repr(C)]
    struct ITimerVal {
        interval: TimeVal,
        value: TimeVal,
    }
    // musl's `struct sigaction`: handler, 128 bytes of mask, flags, restorer.
    #[repr(C)]
    struct SigAction {
        handler: usize,
        mask: [u32; 32],
        flags: i32,
        restorer: usize,
    }
    unsafe extern "C" {
        fn sigaction(sig: i32, act: *const SigAction, old: *mut SigAction) -> i32;
        fn setitimer(which: i32, new: *const ITimerVal, old: *mut ITimerVal) -> i32;
    }
    extern "C" fn handler(_sig: i32, _info: usize, context: *const u8) {
        let i = COUNT.fetch_add(1, Ordering::Relaxed);
        if i >= MOST {
            return;
        }
        // Offsets into the ucontext of musl: aarch64's mcontext starts at 176 with the fault
        // address, then x0..x30 (x30 is the link register) at 184, sp at 432 and pc at 440.
        unsafe {
            #[cfg(target_arch = "aarch64")]
            {
                PCS[i].store(*(context.add(440) as *const u64) as usize, Ordering::Relaxed);
                LRS[i].store(*(context.add(424) as *const u64) as usize, Ordering::Relaxed);
            }
            #[cfg(target_arch = "arm")]
            {
                PCS[i].store(*(context.add(92) as *const u32) as usize, Ordering::Relaxed);
                LRS[i].store(*(context.add(88) as *const u32) as usize, Ordering::Relaxed);
            }
            #[cfg(target_arch = "x86_64")]
            {
                PCS[i].store(*(context.add(168) as *const u64) as usize, Ordering::Relaxed);
                let rsp = *(context.add(160) as *const u64) as usize;
                LRS[i].store(*(rsp as *const u64) as usize, Ordering::Relaxed);
            }
            #[cfg(not(any(target_arch = "aarch64", target_arch = "arm", target_arch = "x86_64")))]
            let _ = context;
        }
    }
    pub fn start() {
        if std::env::var_os("PSP_SAMPLES").is_none() {
            return;
        }
        ON.store(1, Ordering::Relaxed);
        // SA_SIGINFO | SA_RESTART.
        let act = SigAction { handler: handler as usize, mask: [0; 32], flags: 4 | 0x1000_0000, restorer: 0 };
        let timer = ITimerVal {
            interval: TimeVal { sec: 0, usec: 1000 },
            value: TimeVal { sec: 0, usec: 1000 },
        };
        unsafe {
            sigaction(27, &act, std::ptr::null_mut());
            setitimer(2, &timer, std::ptr::null_mut());
        }
    }
    pub fn finish() {
        if ON.load(Ordering::Relaxed) == 0 {
            return;
        }
        let Ok(path) = std::env::var("PSP_SAMPLES") else { return };
        let n = COUNT.load(Ordering::Relaxed).min(MOST);
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
        let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
        let base = maps
            .lines()
            .find(|l| l.ends_with(&exe) && l.split_whitespace().nth(2) == Some("00000000"))
            .and_then(|l| usize::from_str_radix(l.split('-').next()?, 16).ok())
            .unwrap_or(0);
        let mut out = format!("base {base:x}\n");
        for i in 0..n {
            out += &format!("{:x} {:x}\n", PCS[i].load(Ordering::Relaxed), LRS[i].load(Ordering::Relaxed));
        }
        let _ = std::fs::write(format!("{path}.maps"), &maps);
        let _ = std::fs::write(path, out);
    }
}
