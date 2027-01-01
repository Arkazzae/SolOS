//! Headless DS runner. Both 256 x 192 screens are written as a single PPM,
//! top screen first. Cartridge files are only read, never modified.
//!
//! cargo run --release -p nds --example run-nds -- ROM FRAMES OUT.ppm [EVERY]
//!   [--press BUTTON@FRAME[:DURATION]] [--touch X,Y@FRAME[:DURATION]]
//!   [--backup TYPE] [--save GAME.sav] [--wav SOUND.wav]
//!   [--state-in STATE] [--state-out STATE] [--profile] [--jit] [--no-threads] [--frame-times] [--no-idle-skip] [--counters]

use std::{
    fs,
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: run-nds ROM FRAMES OUT.ppm [EVERY] [--press BUTTON@FRAME[:DURATION]] [--touch X,Y@FRAME[:DURATION]] [--backup TYPE] [--save GAME.sav] [--wav SOUND.wav] [--state-in STATE] [--state-out STATE] [--profile] [--jit] [--no-threads] [--frame-times] [--no-idle-skip] [--counters]";

struct Press {
    button: u16,
    first: u32,
    end: u32,
}
struct Touch {
    point: (u16, u16),
    first: u32,
    end: u32,
}

fn parse_touch(value: &str) -> Result<Touch, Box<dyn std::error::Error>> {
    let (point, at) = value
        .split_once('@')
        .ok_or("expected X,Y@FRAME[:DURATION]")?;
    let (x, y) = point.split_once(',').ok_or("expected X,Y coordinates")?;
    let point: (u16, u16) = (x.parse()?, y.parse()?);
    if point.0 >= nds::WIDTH as u16 || point.1 >= nds::HEIGHT as u16 {
        return Err("touch coordinates are outside the lower screen".into());
    }
    let (first, duration) = at.split_once(':').unwrap_or((at, "6"));
    let first: u32 = first.parse()?;
    let duration: u32 = duration.parse()?;
    if first == 0 || duration == 0 {
        return Err("touch frame and duration must be positive".into());
    }
    Ok(Touch {
        point,
        first,
        end: first
            .checked_add(duration)
            .ok_or("touch interval overflow")?,
    })
}

fn parse_press(value: &str) -> Result<Press, Box<dyn std::error::Error>> {
    let (name, at) = value
        .split_once('@')
        .ok_or("expected BUTTON@FRAME[:DURATION]")?;
    let button = match name.to_ascii_lowercase().as_str() {
        "a" => nds::A,
        "b" => nds::B,
        "select" => nds::SELECT,
        "start" => nds::START,
        "right" => nds::RIGHT,
        "left" => nds::LEFT,
        "up" => nds::UP,
        "down" => nds::DOWN,
        "r" => nds::R,
        "l" => nds::L,
        "x" => nds::X,
        "y" => nds::Y,
        _ => return Err("unknown DS button".into()),
    };
    let (first, duration) = at.split_once(':').unwrap_or((at, "6"));
    let first: u32 = first.parse()?;
    let duration: u32 = duration.parse()?;
    if first == 0 || duration == 0 {
        return Err("press frame and duration must be positive".into());
    }
    Ok(Press {
        button,
        first,
        end: first
            .checked_add(duration)
            .ok_or("press interval overflow")?,
    })
}

fn parse_backup(value: &str) -> Result<nds::BackupKind, Box<dyn std::error::Error>> {
    use nds::BackupKind::*;
    Ok(match value.to_ascii_lowercase().as_str() {
        "eeprom512" => Eeprom512, "eeprom8k" => Eeprom8K,
        "eeprom64k" => Eeprom64K, "eeprom128k" => Eeprom128K,
        "flash256k" => Flash256K, "flash512k" => Flash512K,
        "flash1m" => Flash1M, "flash8m" => Flash8M, "fram32k" => Fram32K,
        _ => return Err("unknown backup chip (eeprom512/eeprom8k/eeprom64k/eeprom128k/flash256k/flash512k/flash1m/flash8m/fram32k)".into()),
    })
}

fn destination(path: &Path) -> std::io::Result<PathBuf> {
    if path.exists() {
        return fs::canonicalize(path);
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(fs::canonicalize(parent)?.join(
        path.file_name()
            .ok_or_else(|| std::io::Error::other("missing filename"))?,
    ))
}

fn write_picture(path: &Path, machine: &nds::Nds) -> std::io::Result<()> {
    let mut bytes = format!("P6\n{} {}\n255\n", nds::WIDTH, nds::HEIGHT * 2).into_bytes();
    let channel = |c: u16| ((c << 3) | (c >> 2)) as u8;
    for &pixel in machine.frame() {
        bytes.extend_from_slice(&[
            channel(pixel & 31),
            channel(pixel >> 5 & 31),
            channel(pixel >> 10 & 31),
        ]);
    }
    fs::write(path, bytes)
}

fn write_wave(path: &Path, samples: &[i16]) -> std::io::Result<()> {
    use std::io::Write;
    let bytes = u32::try_from(samples.len())
        .ok()
        .and_then(|n| n.checked_mul(2))
        .filter(|&n| n <= u32::MAX - 36)
        .ok_or_else(|| std::io::Error::other("WAV is larger than the RIFF limit"))?;
    let mut out = std::io::BufWriter::new(fs::File::create(path)?);
    out.write_all(b"RIFF")?;
    out.write_all(&(36 + bytes).to_le_bytes())?;
    out.write_all(b"WAVEfmt ")?;
    for field in [
        16u32,
        1 | 2 << 16,
        nds::SAMPLE_HZ,
        nds::SAMPLE_HZ * 4,
        4 | 16 << 16,
    ] {
        out.write_all(&field.to_le_bytes())?;
    }
    out.write_all(b"data")?;
    out.write_all(&bytes.to_le_bytes())?;
    for sample in samples {
        out.write_all(&sample.to_le_bytes())?;
    }
    out.flush()
}

/// The cartridge image: on 32-bit ARM (the boards, whose RAM the biggest image does not fit)
/// mapped from its file, read into memory elsewhere or if that fails.
fn image(path: &Path) -> std::io::Result<std::sync::Arc<dyn nds::Rom>> {
    #[cfg(target_arch = "arm")]
    if let Some(mapped) = mapped::Image::open(path) {
        return Ok(std::sync::Arc::new(mapped));
    }
    Ok(std::sync::Arc::new(fs::read(path)?))
}

#[cfg(target_arch = "arm")]
mod mapped {
    use std::{fs, os::fd::AsRawFd, path::Path};

    pub struct Image {
        pointer: *const u8,
        len: usize,
    }

    // Safety: a read-only mapping, never unmapped.
    unsafe impl Send for Image {}
    unsafe impl Sync for Image {}

    impl Image {
        pub fn open(path: &Path) -> Option<Self> {
            let file = fs::File::open(path).ok()?;
            let len = file.metadata().ok()?.len() as usize;
            let result: usize;
            // Safety: Linux AArch32 mmap2, a new private read-only mapping; the result is checked.
            unsafe {
                core::arch::asm!("svc #0",
                    in("r7") 192usize,
                    inlateout("r0") 0usize => result,
                    in("r1") len,
                    in("r2") 1usize,
                    in("r3") 2usize,
                    in("r4") file.as_raw_fd() as usize,
                    in("r5") 0usize,
                );
            }
            (result < usize::MAX - 4095).then_some(Self { pointer: result as *const u8, len })
        }
    }

    impl nds::Rom for Image {
        fn bytes(&self) -> &[u8] {
            // Safety: `len` readable bytes, mapped for the rest of the run.
            unsafe { std::slice::from_raw_parts(self.pointer, self.len) }
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut positional = Vec::new();
    let mut presses = Vec::new();
    let mut touches = Vec::new();
    let mut profile = false;
    let mut threads = true;
    let mut frame_times = false;
    let mut counting = false;
    let mut idle_skip = true;
    let mut chaining = true;
    let mut dumps: Vec<(nds::Core, u32, u32)> = Vec::new();
    let mut jit = false;
    let (mut save, mut state_in, mut state_out, mut backup, mut wav) =
        (None, None, None, None, None);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or("missing option value");
        match arg.as_str() {
            "--press" => presses.push(parse_press(&value()?)?),
            "--touch" => touches.push(parse_touch(&value()?)?),
            "--profile" => profile = true,
            "--jit" => jit = true,
            "--no-threads" => threads = false,
            "--frame-times" => frame_times = true,
            "--counters" => counting = true,
            "--no-idle-skip" => idle_skip = false,
            "--no-chain" => chaining = false,
            // --peek arm9|arm7:HEXADDRESS:BYTES: prints that memory (hex words) at the end.
            "--peek" => {
                let spec = value()?;
                let mut parts = spec.split(':');
                let core = if parts.next() == Some("arm7") { nds::Core::Arm7 } else { nds::Core::Arm9 };
                let address = u32::from_str_radix(parts.next().unwrap_or("0"), 16).map_err(|_| "--peek address")?;
                let length = parts.next().and_then(|v| v.parse().ok()).unwrap_or(64);
                dumps.push((core, address, length));
            }
            "--backup" => backup = Some(parse_backup(&value()?)?),
            "--save" => save = Some(PathBuf::from(value()?)),
            "--state-in" => state_in = Some(PathBuf::from(value()?)),
            "--state-out" => state_out = Some(PathBuf::from(value()?)),
            "--wav" => wav = Some(PathBuf::from(value()?)),
            _ if arg.starts_with('-') => {
                return Err(format!("unknown option {arg}\n{USAGE}").into());
            }
            _ => positional.push(arg),
        }
    }
    if !(3..=4).contains(&positional.len()) {
        return Err(USAGE.into());
    }
    let frames: u32 = positional[1].parse()?;
    let every = positional.get(3).map(|s| s.parse::<u32>()).transpose()?;
    if frames == 0 || every == Some(0) {
        return Err("frame counts must be positive".into());
    }
    let source = fs::canonicalize(&positional[0])?;
    let picture = PathBuf::from(&positional[2]);
    let input_state = state_in.as_ref().map(fs::canonicalize).transpose()?;
    let mut outputs = Vec::new();
    for path in [
        Some(&picture),
        save.as_ref(),
        state_out.as_ref(),
        wav.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        let resolved = destination(path)?;
        if resolved == source
            || input_state.as_ref() == Some(&resolved)
            || outputs.contains(&resolved)
        {
            return Err(
                "output paths must be distinct from the ROM, input state and each other".into(),
            );
        }
        outputs.push(resolved);
    }
    let mut snapshots = Vec::new();
    if let Some(interval) = every {
        for frame in (interval..=frames).step_by(interval as usize) {
            let stem = picture
                .file_stem()
                .ok_or("missing picture filename")?
                .to_string_lossy();
            let path = picture.with_file_name(format!("{stem}-{frame:06}.ppm"));
            let resolved = destination(&path)?;
            if resolved == source
                || input_state.as_ref() == Some(&resolved)
                || outputs.contains(&resolved)
            {
                return Err("snapshot path collides with an input or output".into());
            }
            outputs.push(resolved);
            snapshots.push((frame, path));
        }
    }
    let mut machine = nds::Nds::with_rom(image(&source)?)?;
    if let Some(kind) = backup {
        machine.set_backup_kind(kind);
    }
    if let Some(path) = &save {
        match fs::read(path) {
            Ok(bytes) => machine.load_save_data(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    if let Some(path) = state_in {
        machine.load_state(&fs::read(path)?)?;
    }
    eprintln!(
        "{} ({})",
        machine.header().title,
        String::from_utf8_lossy(&machine.header().game_code)
    );
    machine.profile(profile);
    if jit {
        if !nds::Nds::jit_supported() {
            eprintln!("note: this host cannot run translated code; the interpreter runs");
        }
        machine.enable_jit(true);
    }
    machine.set_idle_skip(idle_skip);
    machine.set_chaining(chaining);
    if !threads {
        machine.set_render_threads(false);
    }
    let first_cycle = machine.cycles();
    let started = std::time::Instant::now();
    let mut completed = 0;
    let mut audio = Vec::new();
    let mut times: Vec<f64> = Vec::new();
    let mut counters = None;
    for frame in 1..=frames {
        let held = presses
            .iter()
            .filter(|p| (p.first..p.end).contains(&frame))
            .fold(0, |b, p| b | p.button);
        let touch = touches
            .iter()
            .rev()
            .find(|t| (t.first..t.end).contains(&frame))
            .map(|t| t.point);
        machine.set_touch(touch);
        if counting && frame == 4 {
            // The threads exist by now; count every one of them from here on.
            counters = Some(counters::start());
        }
        let frame_started = frame_times.then(std::time::Instant::now);
        machine.run_frame(held);
        if let Some(t) = frame_started {
            times.push(t.elapsed().as_secs_f64() * 1e3);
        }
        if wav.is_some() {
            audio.extend_from_slice(machine.audio());
        }
        completed = frame;
        if let Some((_, path)) = snapshots.iter().find(|(at, _)| *at == frame) {
            write_picture(path, &machine)?;
            eprintln!("frame={frame} {}", machine.debug_status());
        }
        if machine.fault().is_some() {
            break;
        }
    }
    // Always preserve the last real output when a guest encounters an
    // unsupported opcode, so the diagnostics and picture describe it.
    write_picture(&picture, &machine)?;
    if let Some(path) = save {
        fs::write(path, machine.save_data())?;
    }
    if let Some(path) = state_out {
        fs::write(path, machine.save_state())?;
    }
    for (core, address, length) in dumps {
        let bytes: Vec<String> = (0..length).map(|i| format!("{:02x}", machine.peek(core, address.wrapping_add(i)))).collect();
        eprintln!("PEEK {:?} {address:08x}: {}", core, bytes.join(" "));
    }
    if let Some(path) = wav {
        write_wave(&path, &audio)?;
    }
    let elapsed = started.elapsed().as_secs_f64();
    eprintln!(
        "{completed} frames in {elapsed:.3} s ({:.1} fps), cycles {}",
        f64::from(completed) / elapsed,
        machine.cycles()
    );
    if let Some(c) = &counters {
        counters::report(c, completed.saturating_sub(3));
    }
    if machine.idle_skipped() > 0 {
        eprintln!("idle loops jumped over: {} cycles ({:.1}% of the run)", machine.idle_skipped(), 100.0 * machine.idle_skipped() as f64 / (machine.cycles() - first_cycle).max(1) as f64);
    }
    if frame_times && !times.is_empty() {
        // What a game host feels: a frame over one refresh (16.7 ms) is a missed one.
        let mut sorted = times.clone();
        sorted.sort_by(f64::total_cmp);
        let at = |p: f64| sorted[((sorted.len() - 1) as f64 * p) as usize];
        let over = |ms: f64| times.iter().filter(|&&t| t > ms).count();
        if std::env::var_os("NDS_FRAME_SERIES").is_some() {
            // The mean of every 25 frames, to see where in a run the heavy ones are.
            let means: Vec<String> = times.chunks(25).map(|c| format!("{:.1}", c.iter().sum::<f64>() / c.len() as f64)).collect();
            eprintln!("frame time means per 25 frames: {}", means.join(" "));
        }
        eprintln!(
            "frame times ms: median {:.1}, p90 {:.1}, p99 {:.1}, worst {:.1}; over 16.7 ms: {}, over 20 ms: {}, over 33.4 ms: {} of {}",
            at(0.5), at(0.9), at(0.99), sorted[sorted.len() - 1], over(16.7), over(20.0), over(33.4), times.len()
        );
    }
    if profile {
        eprintln!("{}", machine.profile_report());
    }
    if jit {
        eprintln!("jit: {:?}", machine.jit_stats());
        let [rounds, turns, steps] = machine.loop_counts();
        eprintln!("scheduler: {rounds} rounds, {turns} CPU turns, {steps} interpreted instructions");
    }
    eprintln!("ARM9: {:08x?}", machine.registers(nds::Core::Arm9));
    eprintln!("ARM7: {:08x?}", machine.registers(nds::Core::Arm7));
    eprintln!("{}", machine.debug_status());
    if let Some(fault) = machine.fault() {
        return Err(format!("guest stopped: {fault:?}").into());
    }
    Ok(())
}

/// The ARM CPU's own counters, for each thread: through Linux's
/// perf_event_open, by raw event numbers of the ARMv7/v8 PMU.
#[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
mod counters {
    const EVENTS: [(&str, u64); 9] = [
        ("cycles", 0x11),
        ("instructions", 0x08),
        ("L1I refills", 0x01),
        ("L1D refills", 0x03),
        ("L2D refills", 0x17),
        ("mispredicted branches", 0x10),
        ("branches", 0x12),
        ("L1D TLB refills", 0x05),
        ("L1I TLB refills", 0x02),
    ];

    /// Each thread's name and the counters opened on it.
    pub struct Counters(Vec<(String, Vec<i32>)>);

    /// The system calls used. MMAP is mmap2 on 32-bit ARM, whose offset (in pages) is 0 here anyway.
    #[cfg(target_arch = "arm")]
    mod number {
        pub const PERF_EVENT_OPEN: usize = 364;
        pub const READ: usize = 3;
    }
    #[cfg(target_arch = "aarch64")]
    mod number {
        pub const PERF_EVENT_OPEN: usize = 241;
        pub const READ: usize = 63;
    }

    #[cfg(target_arch = "arm")]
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

    #[cfg(target_arch = "aarch64")]
    fn syscall(number: usize, args: [usize; 6]) -> isize {
        let ret: isize;
        unsafe {
            core::arch::asm!("svc #0",
                in("x8") number,
                inlateout("x0") args[0] => ret,
                in("x1") args[1],
                in("x2") args[2],
                in("x3") args[3],
                in("x4") args[4],
                in("x5") args[5],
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
        let fd = syscall(number::PERF_EVENT_OPEN, [attr.as_ptr() as usize, tid, usize::MAX, usize::MAX, 0, 0]);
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
                    syscall(number::READ, [fd as usize, &mut v as *mut u64 as usize, 8, 0, 0, 0]);
                    v
                })
                .collect();
            let per = |i: usize| counts[i] as f64 / f64::from(frames.max(1)) / 1e6;
            let line: Vec<String> = EVENTS.iter().enumerate().map(|(i, (n, _))| format!("{n} {:.3}M", per(i))).collect();
            eprintln!(
                "thread {name}, a frame: {}; instructions per cycle {:.2}",
                line.join(", "),
                counts[1] as f64 / (counts[0].max(1)) as f64
            );
        }
    }
}

#[cfg(not(any(target_arch = "arm", target_arch = "aarch64")))]
mod counters {
    pub struct Counters;
    pub fn start() -> Counters {
        eprintln!("--counters: this host has no ARM counters");
        Counters
    }
    pub fn report(_: &Counters, _: u32) {}
}
