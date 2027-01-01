//! Headless PS2 diagnostics with optional HLE and streaming read-only discs.

use ps2::{Ps2, StopReason};
use std::{
    env,
    error::Error,
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    path::Path,
    process::ExitCode,
};

use ps2::host::{iso, read_input};

const DEFAULT_BUDGET: u64 = 1_000_000;
const USAGE: &str = "usage: run-ps2 [--hle] [--mc] [--mc-file FILE] [--inspect] [--json] [--extract FILE OUT] [--ls DIR] [--dump-ee FILE] [--dump-iop FILE] [--dump-vram FILE] [--dump-audio FILE] [--frame FILE] [--frames DIR] [--press BUTTON@CYCLE] [--sp ADDRESS] [--gp ADDRESS] [--disc-type cd|dvd] [--rtc UNIX-SECONDS] <program.elf|game.iso|game.chd|--demo> [instruction-budget]";

struct ScheduledPress {
    mask: u16,
    start: u64,
    end: u64,
}

fn parse_press(spec: &str) -> Result<ScheduledPress, Box<dyn Error>> {
    let (btn_str, cycles_str) = spec
        .split_once('@')
        .ok_or("--press takes BUTTON@CYCLE or BUTTON@START..END")?;
    let mask = match btn_str.to_ascii_lowercase().as_str() {
        "start" => ps2::iop_sio2::buttons::START,
        "select" => ps2::iop_sio2::buttons::SELECT,
        "cross" | "x" => ps2::iop_sio2::buttons::CROSS,
        "circle" | "o" => ps2::iop_sio2::buttons::CIRCLE,
        "triangle" | "tri" => ps2::iop_sio2::buttons::TRIANGLE,
        "square" | "sq" => ps2::iop_sio2::buttons::SQUARE,
        "up" => ps2::iop_sio2::buttons::UP,
        "down" => ps2::iop_sio2::buttons::DOWN,
        "left" => ps2::iop_sio2::buttons::LEFT,
        "right" => ps2::iop_sio2::buttons::RIGHT,
        "l1" => ps2::iop_sio2::buttons::L1,
        "l2" => ps2::iop_sio2::buttons::L2,
        "l3" => ps2::iop_sio2::buttons::L3,
        "r1" => ps2::iop_sio2::buttons::R1,
        "r2" => ps2::iop_sio2::buttons::R2,
        "r3" => ps2::iop_sio2::buttons::R3,
        _ => return Err(format!("unknown button: {btn_str}").into()),
    };
    let (start, end) = if let Some((s_str, e_str)) = cycles_str.split_once("..") {
        (s_str.parse::<u64>()?, e_str.parse::<u64>()?)
    } else {
        let s = cycles_str.parse::<u64>()?;
        (s, s.saturating_add(20_000_000))
    };
    if start >= end {
        return Err("a button press must end after it starts".into());
    }
    Ok(ScheduledPress { mask, start, end })
}

/// Hold each button until its last overlapping interval ends. Stop before
/// the next input change, even if a tap fits inside one audio buffer.
fn pad_interval(presses: &[ScheduledPress], now: u64, budget: u64) -> (u16, u64) {
    let mut buttons = u16::MAX;
    let mut until = budget;
    for press in presses {
        if now < press.start {
            until = until.min(press.start);
        } else if now < press.end {
            buttons &= !press.mask;
            until = until.min(press.end);
        }
    }
    (buttons, until - now)
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let json = args.iter().any(|arg| arg == OsStr::new("--json"));
    match run(args) {
        Ok(code) => code,
        Err(error) => {
            if json {
                println!(
                    "{{\"stage\":\"input_error\",\"playable\":false,\"error\":{}}}",
                    json_string(&error.to_string())
                );
            } else {
                eprintln!("run-ps2: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: Vec<OsString>) -> Result<ExitCode, Box<dyn Error>> {
    let mut args = arguments.into_iter();
    let mut input = args.next().ok_or(USAGE)?;
    let mut inspect = false;
    let mut json = false;
    let mut stack = None;
    let mut global = None;
    let mut hle = false;
    let mut memcard = false;
    let mut memcard_file = None;
    let mut memcard_file_new = false;
    let mut disc_type = None;
    let mut rtc = None;
    let mut extract = None;
    let mut list_dir: Option<OsString> = None;
    let mut dump = None;
    let mut dump_iop = None;
    let mut dump_vram = None;
    let mut dump_audio = None;
    let mut frame_path = None;
    let mut frames_dir: Option<OsString> = None;
    let mut scheduled_presses = Vec::new();
    loop {
        if input == OsStr::new("--help") || input == OsStr::new("-h") {
            println!(
                "{USAGE}\nReads ELF or SYSTEM.CNF/BOOT2 from ISO; CHD needs --features chd.\n--inspect validates the ELF without executing it. Default execution is raw EE diagnostics.\n--hle provides partial EE/IOP services and keeps ISO/CHD attached read-only; device coverage remains incomplete.\n--sp/--gp override initial registers; they do not implement firmware services.\n--frame FILE writes the displayed picture as a PPM when the run stops.\n--mc-file FILE keeps the port 0 card image in FILE: read when it is there (a whole card, 8 650 752 bytes), formatted when it is not, written back when the game touched the card or the file was new.\n--dump-ee FILE writes all 32 MiB of EE RAM to FILE when the run stops.\n--extract FILE OUT copies FILE (e.g. cdrom0:\\SLUS_200.00;1) off the disc image to OUT and stops.\n--ls DIR lists a directory of the disc image (e.g. cdrom0:\\PSXDATA) with sizes and stops.\n--disc-type says what the drive reports as the disc (by default a DVD when the image has a UDF bridge or more sectors than a CD); --rtc sets its clock (by default the host's)."
            );
            return Ok(ExitCode::SUCCESS);
        } else if input == OsStr::new("--hle") {
            hle = true;
        } else if input == OsStr::new("--mc") {
            memcard = true;
        } else if input == OsStr::new("--mc-file") {
            memcard_file = Some(
                args.next()
                    .ok_or("--mc-file takes the file to keep the card image in")?,
            );
        } else if input == OsStr::new("--inspect") {
            inspect = true;
        } else if input == OsStr::new("--json") {
            json = true;
        } else if input == OsStr::new("--disc-type") {
            disc_type = Some(match args.next().as_deref().and_then(OsStr::to_str) {
                Some("cd") => ps2::cdvd_hle::DISC_PS2_CD,
                Some("dvd") => ps2::cdvd_hle::DISC_PS2_DVD,
                _ => return Err("--disc-type takes cd or dvd".into()),
            });
        } else if input == OsStr::new("--extract") {
            let name = args
                .next()
                .ok_or("--extract takes the file on the disc and where to write it")?;
            let out = args
                .next()
                .ok_or("--extract takes the file on the disc and where to write it")?;
            extract = Some((name, out));
        } else if input == OsStr::new("--ls") {
            list_dir = Some(args.next().ok_or("--ls takes the directory on the disc")?);
        } else if input == OsStr::new("--frame") {
            frame_path = Some(args.next().ok_or("--frame takes the PPM file to write")?);
        } else if input == OsStr::new("--frames") {
            frames_dir = Some(
                args.next()
                    .ok_or("--frames takes the directory to write the shown fields to")?,
            );
        } else if input == OsStr::new("--dump-ee") {
            dump = Some(
                args.next()
                    .ok_or("--dump-ee takes the file to write EE RAM to")?,
            );
        } else if input == OsStr::new("--dump-iop") {
            dump_iop = Some(
                args.next()
                    .ok_or("--dump-iop takes the file to write IOP RAM to")?,
            );
        } else if input == OsStr::new("--dump-vram") {
            dump_vram = Some(
                args.next()
                    .ok_or("--dump-vram takes the file to write GS VRAM to")?,
            );
        } else if input == OsStr::new("--dump-audio") {
            dump_audio = Some(
                args.next()
                    .ok_or("--dump-audio takes the file to write WAV audio to")?,
            );
        } else if input == OsStr::new("--press") {
            let spec = args
                .next()
                .ok_or("--press takes BUTTON@CYCLE or BUTTON@START..END")?;
            let spec_str = spec
                .to_str()
                .ok_or("press specification must be valid text")?;
            scheduled_presses.push(parse_press(spec_str)?);
        } else if input == OsStr::new("--rtc") {
            let value = args.next().ok_or("missing --rtc seconds")?;
            rtc = Some(
                value
                    .to_str()
                    .ok_or("--rtc takes seconds since 1970")?
                    .parse::<i64>()?,
            );
        } else if input == OsStr::new("--sp") || input == OsStr::new("--gp") {
            let value = args.next().ok_or("missing register address")?;
            let value = value
                .to_str()
                .ok_or("register address must be an integer")?;
            let value = if let Some(hex) = value.strip_prefix("0x") {
                u32::from_str_radix(hex, 16)?
            } else {
                value.parse()?
            };
            if input == OsStr::new("--sp") {
                stack = Some(value);
            } else {
                global = Some(value);
            }
        } else {
            break;
        }
        input = args.next().ok_or(USAGE)?;
    }
    if let Some(dir) = list_dir {
        let (_, disc) = read_input(Path::new(&input), true)?;
        let mut fs = ps2::disc_fs::DiscFs::new(disc.ok_or("--ls needs a disc image")?)?;
        for entry in fs.read_dir(dir.to_str().ok_or("disc paths are text")?)? {
            let kind = if entry.is_directory { "dir " } else { "file" };
            println!("{kind} {:>10}  {}", entry.size, entry.name);
        }
        return Ok(ExitCode::SUCCESS);
    }
    if let Some((name, out)) = extract {
        // A file off a disc image (ISO or CHD), e.g. a module to read imports from.
        let (_, disc) = read_input(Path::new(&input), true)?;
        let mut fs = ps2::disc_fs::DiscFs::new(disc.ok_or("--extract needs a disc image")?)?;
        let bytes = fs.read_file(name.to_str().ok_or("disc paths are text")?, 256 << 20)?;
        fs::write(&out, &bytes)?;
        eprintln!("{} bytes", bytes.len());
        return Ok(ExitCode::SUCCESS);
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
    let demo = input == OsStr::new("--demo");
    let (program, mut runtime_disc) = if demo {
        (
            iso::Program {
                bytes: demo_elf(),
                source: "synthetic sum 1..10".into(),
            },
            None,
        )
    } else {
        read_input(Path::new(&input), hle && !inspect)?
    };
    let boot_path = if demo {
        "host:sum-demo.elf".to_owned()
    } else if program.source == "ELF" {
        format!(
            "host:{}",
            Path::new(&input)
                .file_name()
                .unwrap_or(input.as_os_str())
                .to_string_lossy()
        )
    } else {
        format!("cdrom0:\\{}", program.source.replace('/', "\\"))
    };
    let loaded = if hle {
        // The host tells the drive what disc it holds and the time, as a
        // console's mechanism and clock would.
        let mut profile = ps2::cdvd_hle::DriveProfile::default();
        if let Some(disc) = runtime_disc.as_mut() {
            profile.disc_type = Some(match disc_type {
                Some(kind) => kind,
                None => ps2::cdvd_hle::infer_disc_type(disc.as_mut())
                    .map_err(|error| error.to_string())?,
            });
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs() as i64);
            profile.rtc = Some(ps2::cdvd_hle::rtc_from_unix(rtc.unwrap_or(now)));
        }
        Ps2::boot_elf_with_drive_profile(&program.bytes, boot_path.as_bytes(), profile)
            .map_err(|error| error.to_string())
    } else {
        Ps2::with_elf(&program.bytes).map_err(|error| error.to_string())
    };
    let mut machine = match loaded {
        Ok(machine) => machine,
        Err(error) if json => {
            println!(
                "{{\"stage\":\"input_error\",\"playable\":false,\"source\":{},\"elf_bytes\":{},\"elf_metadata\":{},\"error\":{}}}",
                json_string(&program.source),
                program.bytes.len(),
                elf_metadata(&program.bytes),
                json_string(&error.to_string())
            );
            return Ok(ExitCode::FAILURE);
        }
        Err(error) => return Err(error.into()),
    };
    if let Some(disc) = runtime_disc {
        machine.attach_disc(disc)?;
    }
    if let Some(path) = &memcard_file {
        // The card whose image lives in a host file: read when the file is
        // there, formatted when it is not, and written back after the run so
        // saves survive it.
        memcard_file_new = !Path::new(path).exists();
        let rows = if memcard_file_new {
            ps2::mc::formatted_image()
        } else {
            let bytes = fs::read(path)?;
            if bytes.len() != ps2::mc::CARD_BYTES {
                return Err(format!(
                    "{}: a card file holds {} bytes, found {}",
                    path.to_string_lossy(),
                    ps2::mc::CARD_BYTES,
                    bytes.len()
                )
                .into());
            }
            bytes
        };
        if !machine.connect_memcard_image(0, rows) {
            return Err("the card image was refused".into());
        }
    } else if memcard {
        // The card is a host-attached device like a pad: formatted at plug
        // time, answering SIO2 port 0 slot 1 for whatever guest loads MCMAN.
        machine.connect_memcard(0);
    }
    if let Some(value) = stack {
        machine.cpu_mut().r[29] = u128::from(value);
    }
    if let Some(value) = global {
        machine.cpu_mut().r[28] = u128::from(value);
    }
    if let Some(dir) = frames_dir.as_deref().map(Path::new) {
        // The GS output as the host sees it: every shown field goes through
        // the machine's sink, and each picture that changed is kept in its
        // own PPM named for the field it first appeared on.
        fs::create_dir_all(dir)?;
        let dir = dir.to_path_buf();
        let mut shown: Option<(u32, u32, Vec<u32>)> = None;
        let mut field = 0u64;
        machine.set_frame_sink(move |frame: ps2::gs::Frame| {
            field += 1;
            let unchanged = shown.as_ref().is_some_and(|(width, height, pixels)| {
                *width == frame.width && *height == frame.height && *pixels == frame.pixels
            });
            if unchanged {
                return;
            }
            shown = Some((frame.width, frame.height, frame.pixels.clone()));
            let path = dir.join(format!("field_{field:06}.ppm"));
            if let Err(error) = fs::write(&path, ppm(&frame)) {
                eprintln!("cannot write {}: {error}", path.display());
            }
        });
    }
    let entry = machine.cpu().pc;
    let mut fault = None;
    let mut code = None;
    let mut recorded_audio = Vec::new();
    let stage = if inspect {
        "loaded"
    } else {
        let mut executed = 0;
        let stop = loop {
            let (buttons, remaining) = pad_interval(&scheduled_presses, executed, budget);
            if !scheduled_presses.is_empty() {
                machine.set_pad_buttons(0, buttons);
            }
            let chunk = if dump_audio.is_some() {
                remaining.min(5_000_000)
            } else {
                remaining
            };
            let result = machine.run(chunk);
            if dump_audio.is_some() {
                recorded_audio.extend(machine.drain_audio());
            }
            executed += chunk;
            if executed >= budget
                || !matches!(&result, Ok(r) if r.reason == StopReason::BudgetExhausted)
            {
                break result;
            }
        };
        match stop {
            Ok(result) => match result.reason {
                StopReason::BudgetExhausted => "budget",
                StopReason::Syscall { code: value } => {
                    code = Some(value);
                    "syscall"
                }
                StopReason::Break { code: value } => {
                    code = Some(value);
                    "break"
                }
                StopReason::Exited { status } => {
                    code = Some(status as u32);
                    "exited"
                }
                StopReason::Waiting => "waiting",
            },
            Err(error) => {
                let stage = if matches!(error, ps2::CpuError::Kernel { .. }) {
                    "kernel_error"
                } else if matches!(error, ps2::CpuError::IopHle { .. }) {
                    "iop_hle_error"
                } else {
                    "cpu_error"
                };
                fault = Some(error.to_string());
                stage
            }
        }
    };
    if let Some(path) = &frame_path {
        // The picture the GS shows when the run stops, as a binary PPM.
        match machine.frame() {
            Ok(frame) => fs::write(path, ppm(&frame))?,
            Err(error) => eprintln!("no frame: {error}"),
        }
    }
    if let Some(path) = &dump {
        // All of EE RAM as the run left it, for reading the game's own state.
        fs::write(path, machine.memory().read(0, ps2::memory::RAM_SIZE)?)?;
    }
    if let Some(path) = &dump_iop {
        // All 2 MiB of IOP RAM as the run left it.
        fs::write(path, machine.memory().read(0x1c00_0000, 2 * 1024 * 1024)?)?;
    }
    if let Some(path) = &dump_vram {
        // All 4 MiB of GS VRAM as the run left it.
        fs::write(path, machine.memory().gs.vram())?;
    }
    if let Some(path) = &dump_audio {
        write_wav(Path::new(path), &recorded_audio)?;
    }
    if let Some(path) = &memcard_file {
        // The card goes back to its file when the game wrote to it, or when
        // the file only now appears; a read-only run leaves it untouched.
        let card = machine.memory().iop_hardware.sio2.card(0);
        let touched = card.is_some_and(|card| card.bytes_written() + card.blocks_erased() > 0);
        if let Some(image) = card.filter(|_| touched || memcard_file_new).and_then(|card| card.image())
        {
            fs::write(path, image)?;
        }
    }
    let executable = machine.executable().unwrap();
    if json {
        let syscall_args = format!(
            "[{}]",
            (4..9)
                .map(|index| (machine.cpu().r[index] as u32).to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        let registers = format!(
            "[{}]",
            machine
                .cpu()
                .r
                .iter()
                .map(|value| format!("\"0x{value:032x}\""))
                .collect::<Vec<_>>()
                .join(",")
        );
        let peripherals = peripheral_state(&machine);
        let iop_hle = iop_hle_state(&machine);
        println!(
            "{{\"stage\":{},\"playable\":false,\"hle\":{},\"syscalls\":{},\"source\":{},\"elf_bytes\":{},\"entry\":{},\"segments\":{},\"elf_layout\":{},\"gp\":{},\"instructions\":{},\"pc\":{},\"r2\":{},\"r3\":{},\"syscall_args\":{},\"opcode\":{},\"registers\":{},\"hle_current_thread\":{},\"ee_console\":{},\"ee_threads\":{},\"ee_semaphores\":{},\"ee_handlers\":{},\"peripherals\":{},\"iop_hle\":{},\"code\":{},\"error\":{}}}",
            json_string(stage),
            hle,
            machine.kernel().map_or(0, |kernel| kernel.syscalls()),
            json_string(&program.source),
            program.bytes.len(),
            entry,
            executable.segments.len(),
            elf_layout(&program.bytes),
            executable
                .gp
                .map_or_else(|| "null".into(), |v| v.to_string()),
            machine.instructions(),
            machine.cpu().pc,
            json_string(&format!("0x{:032x}", machine.cpu().r[2])),
            json_string(&format!("0x{:032x}", machine.cpu().r[3])),
            syscall_args,
            machine
                .memory()
                .read_u32(machine.cpu().pc)
                .map_or_else(|_| "null".into(), |v| format!("\"0x{v:08x}\"")),
            registers,
            machine.kernel().map_or_else(
                || "null".into(),
                |kernel| kernel.current_thread().to_string()
            ),
            machine.kernel().map_or_else(
                || "null".into(),
                |kernel| {
                    let (captured, written) = kernel.console();
                    let tail: String = captured[captured.len().saturating_sub(256)..]
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                    format!(
                        "{{\"total_written\":{written},\"tail_hex\":{}}}",
                        json_string(&tail)
                    )
                }
            ),
            machine.kernel().map_or_else(|| "null".into(), ee_threads),
            machine.kernel().map_or_else(|| "[]".into(), ee_semaphores),
            machine.kernel().map_or_else(|| "[]".into(), ee_handlers),
            peripherals,
            iop_hle,
            code.map_or_else(|| "null".into(), |v| v.to_string()),
            fault
                .as_ref()
                .map_or_else(|| "null".into(), |e| json_string(e))
        );
    } else {
        println!(
            "source={} elf_bytes={} entry=0x{entry:08x} segments={} ({})",
            program.source,
            program.bytes.len(),
            executable.segments.len(),
            if hle {
                "partial EE kernel HLE"
            } else {
                "raw EE diagnostics"
            }
        );
        println!(
            "stage={stage} instructions={} pc=0x{:08x} r2=0x{:032x}",
            machine.instructions(),
            machine.cpu().pc,
            machine.cpu().r[2]
        );
        if let Some(error) = &fault {
            eprintln!("run-ps2: {error}");
        }
    }
    if fault.is_some() {
        return Ok(ExitCode::FAILURE);
    }
    if demo && !inspect && (stage != "break" || machine.cpu().r[2] != 55) {
        return Err("synthetic demo did not reach BREAK with sum 55".into());
    }
    Ok(ExitCode::SUCCESS)
}

/// The shown frame as a binary PPM: RGB, host alpha dropped.
fn ppm(frame: &ps2::gs::Frame) -> Vec<u8> {
    let mut ppm = format!("P6\n{} {}\n255\n", frame.width, frame.height).into_bytes();
    for pixel in &frame.pixels {
        ppm.extend_from_slice(&[*pixel as u8, (pixel >> 8) as u8, (pixel >> 16) as u8]);
    }
    ppm
}

fn peripheral_state(machine: &Ps2) -> String {
    let memory = machine.memory();
    let mut entries: Vec<_> = [
        ("intc_stat", 0x1000_f000),
        ("intc_mask", 0x1000_f010),
        ("t0_count", 0x1000_0000),
        ("t0_mode", 0x1000_0010),
        ("t0_comp", 0x1000_0020),
        ("t1_count", 0x1000_0800),
        ("t1_mode", 0x1000_0810),
        ("t1_comp", 0x1000_0820),
        ("t2_count", 0x1000_1000),
        ("t2_mode", 0x1000_1010),
        ("t2_comp", 0x1000_1020),
        ("t3_count", 0x1000_1800),
        ("t3_mode", 0x1000_1810),
        ("t3_comp", 0x1000_1820),
        ("d_stat", 0x1000_e010),
        ("gif_stat", 0x1000_3020),
        ("vif0_stat", 0x1000_3800),
        ("vif1_stat", 0x1000_3c00),
        ("d0_chcr", 0x1000_8000),
        ("d1_chcr", 0x1000_9000),
        ("d1_madr", 0x1000_9010),
        ("d1_qwc", 0x1000_9020),
        ("d1_tadr", 0x1000_9030),
        ("d1_asr0", 0x1000_9040),
        ("d1_asr1", 0x1000_9050),
        ("d2_chcr", 0x1000_a000),
        ("d2_madr", 0x1000_a010),
        ("d2_qwc", 0x1000_a020),
        ("d2_tadr", 0x1000_a030),
        ("d5_chcr", 0x1000_c000),
        ("d6_chcr", 0x1000_c400),
        ("d8_chcr", 0x1000_d000),
        ("d9_chcr", 0x1000_d400),
        ("mscom", 0x1000_f200),
        ("smcom", 0x1000_f210),
        ("msflag", 0x1000_f220),
        ("smflag", 0x1000_f230),
    ]
    .into_iter()
    .map(|(name, address)| {
        let value = memory
            .read_u32(address)
            .map_or_else(|_| "null".into(), |value| value.to_string());
        format!("\"{name}\":{value}")
    })
    .collect();
    entries.push(format!("\"intc_dispatched\":{}", memory.hardware.intc_dispatched));
    entries.push(format!("\"video_fields\":{}", machine.video_timing().fields()));
    entries.push(format!("\"video_lines\":{}", machine.video_timing().lines()));
    if let Ok(smode1) = memory.gs.read_hw(0x10) {
        entries.push(format!("\"gs_smode1\":{smode1}"));
    }
    if let Ok(smode2) = memory.gs.read_hw(0x20) {
        entries.push(format!("\"gs_smode2\":{smode2}"));
    }
    if let Ok(pmode) = memory.gs.read_hw(0x00) {
        entries.push(format!("\"gs_pmode\":{pmode}"));
    }
    if let Ok(dispfb1) = memory.gs.read_hw(0x70) {
        entries.push(format!("\"gs_dispfb1\":{dispfb1}"));
    }
    if let Ok(display1) = memory.gs.read_hw(0x80) {
        entries.push(format!("\"gs_display1\":{display1}"));
    }
    if let Ok(dispfb2) = memory.gs.read_hw(0x90) {
        entries.push(format!("\"gs_dispfb2\":{dispfb2}"));
    }
    if let Ok(display2) = memory.gs.read_hw(0xa0) {
        entries.push(format!("\"gs_display2\":{display2}"));
    }
    if let Ok(bgcolor) = memory.gs.read_hw(0xe0) {
        entries.push(format!("\"gs_bgcolor\":{bgcolor}"));
    }
    if let Some(frame1) = memory.gs.register(0x4c) {
        entries.push(format!("\"gs_frame1\":{frame1}"));
    }
    if let Some(frame2) = memory.gs.register(0x4d) {
        entries.push(format!("\"gs_frame2\":{frame2}"));
    }
    let non_zero_vram = memory.gs.vram().iter().filter(|&&b| b != 0).count();
    entries.push(format!("\"gs_vram_non_zero\":{non_zero_vram}"));
    if let Some(kernel) = machine.kernel() {
        entries.push(format!("\"interrupt_dispatches\":{}", kernel.interrupt_dispatches()));
        entries.push(format!("\"in_interrupt\":{}", kernel.in_interrupt()));
    }
    let tags: Vec<String> = memory
        .dma_tags()
        .map(|(channel, tadr, tag)| format!("[{channel},{tadr},\"{tag:#018x}\"]"))
        .collect();
    entries.push(format!("\"dma_tags\":[{}]", tags.join(",")));
    entries.push(format!("\"gs_draws\":{}", memory.gs.draws()));
    entries.push(format!("\"gs_irq\":{}", memory.gs.interrupt_pending()));
    entries.push(format!("\"cp0_status\":{}", machine.cpu().cop0.r[12]));
    entries.push(format!("\"cp0_count\":{}", machine.cpu().cop0.r[9]));
    entries.push(format!("\"cp0_config\":{}", machine.cpu().cop0.r[16]));
    entries.push(format!("\"cp0_taglo\":{}", machine.cpu().cop0.r[28]));
    entries.push(format!("\"cp0_taghi\":{}", machine.cpu().cop0.r[29]));
    entries.push(format!("\"iop_devices\":{}", iop_device_state(memory)));
    for index in 0..3 {
        let value = machine
            .kernel()
            .and_then(|kernel| kernel.sif_system_register(0x8000_0000 + index))
            .map_or_else(|| "null".into(), |value| value.to_string());
        entries.push(format!("\"sif_system{index}\":{value}"));
    }
    format!("{{{}}}", entries.join(","))
}

fn iop_device_state(memory: &ps2::Memory) -> String {
    let last_error = memory
        .iop_hardware
        .last_error
        .map_or_else(|| "null".into(), |error| json_string(&error.to_string()));
    let ohci = [
        ("control", 4),
        ("command", 8),
        ("interrupt_status", 0xc),
        ("interrupt_enable", 0x10),
        ("hcca", 0x18),
        ("control_current", 0x24),
        ("bulk_current", 0x2c),
        ("done_head", 0x30),
        ("frame_number", 0x3c),
    ]
    .map(|(name, offset)| {
        let value = memory
            .ohci
            .read(offset)
            .map_or_else(|_| "null".into(), |value| value.to_string());
        format!("\"{name}\":{value}")
    })
    .join(",");
    let cores = (0..2)
        .map(|core| {
            let s = memory.spu2.snapshot(core).unwrap();
            let base = core as u32 * 0x400;
            let global = 0x760 + core as u32 * 0x28;
            let mmix = memory.spu2.read16(base + 0x198).unwrap_or(0);
            let mvol_l = memory.spu2.read16(global).unwrap_or(0);
            let mvol_r = memory.spu2.read16(global + 2).unwrap_or(0);
            let evol_l = memory.spu2.read16(global + 4).unwrap_or(0);
            let evol_r = memory.spu2.read16(global + 6).unwrap_or(0);
            let avol_l = memory.spu2.read16(global + 8).unwrap_or(0);
            let avol_r = memory.spu2.read16(global + 10).unwrap_or(0);
            let bvol_l = memory.spu2.read16(global + 12).unwrap_or(0);
            let bvol_r = memory.spu2.read16(global + 14).unwrap_or(0);
            format!(
                "{{\"attr\":{},\"statx\":{},\"tsa\":{},\"irqa\":{},\"endx\":{},\"pio_queued\":{},\"dma_remaining\":{},\"dma_accepted\":{},\"dma_credit\":{},\"dma_clock_enabled\":{},\"active_voices\":{},\"samples\":{},\"sample_phase\":{},\"audio_dropped\":{},\"mmix\":{},\"mvol\":[{},{}],\"evol\":[{},{}],\"avol\":[{},{}],\"bvol\":[{},{}]}}",
                s.attr, s.statx, s.tsa, s.irqa, s.endx, s.pio_queued,
                s.dma_remaining, s.dma_accepted, s.dma_credit,
                s.dma_clock_enabled, s.active_voices, s.samples,
                s.sample_phase, s.audio_dropped,
                mmix, mvol_l, mvol_r, evol_l, evol_r, avol_l, avol_r, bvol_l, bvol_r
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let regs = memory
        .spu2
        .non_zero_regs()
        .iter()
        .map(|(offset, val)| format!("[{offset},{val}]"))
        .collect::<Vec<_>>()
        .join(",");
    let auto0_nz = memory.spu2.ram()[0x2000..0x2400].iter().filter(|&&w| w != 0).count();
    let auto1_nz = memory.spu2.ram()[0x2400..0x2800].iter().filter(|&&w| w != 0).count();
    let ch4 = memory.iop_hardware.dma.channels[4];
    let sio2 = memory.iop_hardware.sio2.snapshot();
    let sio2_json = format!(
        "{{\"batch_id\":{},\"control\":{},\"interrupt_status\":{},\"active\":{},\"completed_batches\":{},\"wire_bytes\":{},\"pad_connected\":[{},{}],\"pad_buttons\":[{},{}],\"card_connected\":[{},{}],\"card_commands\":[{},{}],\"card_auth_commands\":[{},{}],\"card_unknown_commands\":[{},{}],\"card_last_command\":[\"0x{:02x}\",\"0x{:02x}\"]}}",
        sio2.batch_id,
        sio2.control,
        sio2.interrupt_status,
        sio2.active,
        sio2.completed_batches,
        sio2.wire_bytes,
        sio2.pad_connected[0],
        sio2.pad_connected[1],
        sio2.pad_buttons[0],
        sio2.pad_buttons[1],
        sio2.card_connected[0],
        sio2.card_connected[1],
        sio2.card_commands[0],
        sio2.card_commands[1],
        sio2.card_auth_commands[0],
        sio2.card_auth_commands[1],
        sio2.card_unknown_commands[0],
        sio2.card_unknown_commands[1],
        sio2.card_last_command[0],
        sio2.card_last_command[1],
    );
    format!(
        "{{\"last_error\":{last_error},\"ohci\":{{\"enabled\":{},\"dma_enabled\":{},{ohci}}},\"spu2\":{{\"irq\":{},\"cores\":[{cores}],\"auto_nz\":[{},{}],\"ch4\":[{},{},{}],\"regs\":[{regs}]}},\"sio2\":{sio2_json}}}",
        memory.usb_enabled(),
        memory.iop_hardware.dma.read(0x1f80_1570).unwrap_or(0) & (1 << 27) != 0,
        memory.spu2.irq_pending(),
        auto0_nz, auto1_nz,
        ch4.madr, ch4.bcr, ch4.chcr
    )
}

fn iop_hle_state(machine: &Ps2) -> String {
    let Some(service) = machine.iop_hle() else {
        return "null".into();
    };
    let snapshot = service.snapshot();
    let optional = |value: Option<u32>| value.map_or_else(|| "null".into(), |v| v.to_string());
    let last_call = snapshot.last_call.map_or_else(
        || "null".into(),
        |(sid, function)| format!("{{\"sid\":{sid},\"function\":{function}}}"),
    );
    let phase = snapshot
        .reboot_phase
        .map_or_else(|| "null".into(), |p| json_string(&format!("{p:?}")));
    let firmware = snapshot
        .firmware_profile
        .map_or_else(|| "null".into(), |p| json_string(&p.name()));
    let timers = (0..6)
        .map(|index| {
            let timer = machine.memory().iop_hardware.timers.snapshot(index).unwrap();
            format!(
                "{{\"count\":{},\"target\":{},\"mode\":{},\"phase\":{},\"waiting_for_gate\":{},\"irq_events\":{}}}",
                timer.count, timer.target, timer.mode, timer.phase,
                timer.waiting_for_gate, timer.irq_events
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let binds = snapshot
        .binds
        .iter()
        .map(|&(sid, bound)| format!("{{\"sid\":{sid},\"bound\":{bound}}}"))
        .collect::<Vec<_>>()
        .join(",");
    let calls = snapshot
        .calls
        .iter()
        .map(|&(sid, function)| format!("{{\"sid\":{sid},\"function\":{function}}}"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"generation\":{},\"reboots_completed\":{},\"reboot_phase\":{},\"firmware_profile\":{},\"transfers_cancelled\":{},\"calls_cancelled\":{},\"commands_received\":{},\"calls_executed\":{},\"last_command\":{},\"last_bind\":{},\"binds\":[{binds}],\"calls\":[{calls}],\"last_call\":{},\"requests_pending\":{},\"replies_pending\":{},\"command_initialized\":{},\"rpc_initialized\":{},\"peer_rpc_initialized\":{},\"ee_buffer\":{},\"transfers_started\":{},\"transfers_completed\":{},\"timers\":[{timers}],\"bios\":{}}}",
        snapshot.generation,
        snapshot.reboots_completed,
        phase,
        firmware,
        snapshot.transfers_cancelled,
        snapshot.calls_cancelled,
        snapshot.commands_received,
        snapshot.calls_executed,
        optional(snapshot.last_command),
        optional(snapshot.last_bind),
        last_call,
        snapshot.requests_pending,
        snapshot.replies_pending,
        snapshot.command_initialized,
        snapshot.rpc_initialized,
        snapshot.peer_rpc_initialized,
        optional(snapshot.ee_buffer),
        snapshot.transfers_started,
        snapshot.transfers_completed,
        iop_bios_state(service.bios()),
    )
}

/// Each EE thread: id, priority, state, the semaphore it waits on,
/// suspension, wakeups and its saved PC/RA (null while it runs).
fn ee_threads(kernel: &ps2::kernel::Kernel) -> String {
    let threads: Vec<String> = kernel
        .threads()
        .iter()
        .map(|t| {
            let regs = kernel.thread_context(t.id).map(|ctx| {
                format!(
                    ",\"s0\":\"0x{:08x}\",\"s1\":\"0x{:08x}\",\"s2\":\"0x{:08x}\",\"sp\":\"0x{:08x}\",\"a0\":\"0x{:08x}\",\"a1\":\"0x{:08x}\"",
                    ctx.r[16] as u32,
                    ctx.r[17] as u32,
                    ctx.r[18] as u32,
                    ctx.r[29] as u32,
                    ctx.r[4] as u32,
                    ctx.r[5] as u32,
                )
            }).unwrap_or_default();
            format!(
                "{{\"id\":{},\"priority\":{},\"state\":{},\"semaphore\":{},\"suspended\":{},\"wakeups\":{},\"pc\":{},\"ra\":{}{}}}",
                t.id,
                t.priority,
                json_string(t.state),
                t.semaphore.map_or("null".into(), |s| s.to_string()),
                t.suspended,
                t.wakeups,
                t.pc.map_or("null".into(), |(pc, _)| format!("\"0x{pc:08x}\"")),
                t.pc.map_or("null".into(), |(_, ra)| format!("\"0x{ra:08x}\"")),
                regs,
            )
        })
        .collect();
    format!("[{}]", threads.join(","))
}

fn ee_semaphores(kernel: &ps2::kernel::Kernel) -> String {
    let semas: Vec<String> = kernel
        .semaphores()
        .iter()
        .enumerate()
        .filter_map(|(id, opt)| {
            let (count, max, waiters) = opt.as_ref()?;
            Some(format!(
                "{{\"id\":{},\"count\":{},\"max\":{},\"waiters\":{:?}}}",
                id, count, max, waiters
            ))
        })
        .collect();
    format!("[{}]", semas.join(","))
}

fn ee_handlers(kernel: &ps2::kernel::Kernel) -> String {
    let intc: Vec<String> = kernel
        .intc_handlers()
        .iter()
        .map(|(c, a, arg)| {
            format!("{{\"type\":\"intc\",\"cause\":{c},\"addr\":\"0x{a:08x}\",\"arg\":\"0x{arg:08x}\"}}")
        })
        .collect();
    let dmac: Vec<String> = kernel
        .dmac_handlers()
        .iter()
        .map(|(c, a, arg)| {
            format!("{{\"type\":\"dmac\",\"cause\":{c},\"addr\":\"0x{a:08x}\",\"arg\":\"0x{arg:08x}\"}}")
        })
        .collect();
    format!("[{}]", [intc, dmac].concat().join(","))
}

/// Each IOP thread: id, the module its entry lies in, priority, state (with
/// what it waits for) and its saved PC/RA (null while it is out for a step).
fn iop_threads(bios: &ps2::iop_bios::Bios) -> String {
    let kernel = bios.kernel();
    let modules: Vec<_> = bios.module_statuses().collect();
    let threads: Vec<String> = kernel
        .thread_ids()
        .filter_map(|id| kernel.thread_status(id).ok())
        .map(|t| {
            let entry = t.config.entry & 0x1f_ffff;
            let module = modules
                .iter()
                .find(|m| entry >= m.base && entry - m.base < m.size)
                .and_then(|m| m.name.clone())
                .unwrap_or_else(|| "native".into());
            let pc = kernel.thread_pc(t.id);
            format!(
                "{{\"id\":{},\"module\":{},\"priority\":{},\"state\":{},\"suspended\":{},\"pc\":{},\"ra\":{}}}",
                t.id,
                json_string(&module),
                t.priority,
                json_string(&format!("{:?}", t.state)),
                t.suspended,
                pc.map_or("null".into(), |(pc, _)| format!("\"0x{pc:08x}\"")),
                pc.map_or("null".into(), |(_, ra)| format!("\"0x{ra:08x}\"")),
            )
        })
        .collect();
    format!("[{}]", threads.join(","))
}

fn iop_bios_state(bios: &ps2::iop_bios::Bios) -> String {
    let console = bios.console();
    let captured = console.snapshot();
    let tail: String = captured[captured.len().saturating_sub(256)..]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dma = bios.sif_dma().snapshot();
    let vblank = bios.vblank().snapshot();
    let vblank_bits = bios
        .kernel()
        .event_status(vblank.event_id)
        .map_or(0, |event| event.current);
    let active = vblank
        .active
        .map_or_else(|| "null".into(), |edge| json_string(&format!("{edge:?}")));
    let vblank_state = format!(
        "{{\"event_bits\":{vblank_bits},\"start_handlers\":{},\"end_handlers\":{},\"free_guest_slots\":{},\"serviced_starts\":{},\"serviced_ends\":{},\"active\":{active},\"callback_inflight\":{}}}",
        vblank.start_handlers,
        vblank.end_handlers,
        vblank.free_guest_slots,
        vblank.serviced_starts,
        vblank.serviced_ends,
        vblank.callback_token.is_some()
    );
    let modules = bios
        .module_statuses()
        .map(|m| {
            let name = m.name.map_or_else(|| "null".into(), |n| json_string(&n));
            format!(
                "{{\"id\":{},\"name\":{},\"base\":{},\"size\":{},\"image_size\":{},\"state\":{}}}",
                m.id,
                name,
                m.base,
                m.size,
                m.image_size,
                json_string(&format!("{:?}", m.state))
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let rpc = bios.rpc();
    let servers = rpc
        .servers()
        .map(|s| {
            format!(
                "{{\"sid\":{},\"address\":{},\"buffer\":{}}}",
                s.sid, s.address, s.buffer
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let rpc_state = format!(
        "{{\"servers\":[{servers}],\"pending_calls\":{},\"outbound_pending\":{}}}",
        rpc.pending_calls(),
        rpc.outbound_pending()
    );
    let (last_failed, failed_loads) = bios.failed_loads();
    let last_failed = last_failed.map_or("null".to_owned(), |f| {
        format!(
            "{{\"path\":{},\"result\":{},\"reason\":{}}}",
            json_string(&f.path),
            f.result,
            json_string(&f.reason)
        )
    });
    format!(
        "{{\"modules\":[{modules}],\"threads\":{},\"failed_loads\":{failed_loads},\"last_failed_load\":{last_failed},\"system_status_bits\":{},\"vblank\":{vblank_state},\"console\":{{\"captured_bytes\":{},\"total_written\":{},\"evicted_bytes\":{},\"tail_hex\":{}}},\"rpc\":{rpc_state},\"sif_dma\":{{\"queued_requests\":{},\"queued_descriptors\":{},\"active_requests\":{},\"active_descriptors\":{},\"requests_submitted\":{},\"requests_completed\":{},\"requests_cancelled\":{},\"source_bytes_accepted\":{},\"queued_callbacks\":{},\"active_callbacks\":{},\"ready_callbacks\":{},\"inflight_callbacks\":{},\"callbacks_submitted\":{},\"callbacks_completed\":{},\"callbacks_cancelled\":{}}}}}",
        iop_threads(bios),
        bios.system_status_bits(),
        captured.len(),
        console.total_written(),
        console.capture_evicted(),
        json_string(&tail),
        dma.queued_requests,
        dma.queued_descriptors,
        dma.active_requests,
        dma.active_descriptors,
        dma.requests_submitted,
        dma.requests_completed,
        dma.requests_cancelled,
        dma.source_bytes_accepted,
        dma.queued_callbacks,
        dma.active_callbacks,
        dma.ready_callbacks,
        dma.inflight_callbacks,
        dma.callbacks_submitted,
        dma.callbacks_completed,
        dma.callbacks_cancelled,
    )
}

// Bound every metadata read independently: this also describes rejected ELF files.
fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn half(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn program_headers(bytes: &[u8]) -> Vec<[u32; 8]> {
    let (Some(offset), Some(count), Some(width)) =
        (word(bytes, 28), half(bytes, 44), half(bytes, 42))
    else {
        return Vec::new();
    };
    if width != 32 {
        return Vec::new();
    }
    (0..usize::from(count).min(4096))
        .filter_map(|index| {
            let at = (offset as usize).checked_add(index * 32)?;
            let raw = bytes.get(at..at.checked_add(32)?)?;
            Some(std::array::from_fn(|field| word(raw, field * 4).unwrap()))
        })
        .collect()
}

fn elf_layout(bytes: &[u8]) -> String {
    let entries: Vec<_> = program_headers(bytes).into_iter().filter_map(|header| {
        let [kind, file, address, _, file_size, memory_size, flags, align] = header;
        if kind != 1 { return None; }
        Some(format!("{{\"offset\":{file},\"address\":{address},\"file_size\":{file_size},\"memory_size\":{memory_size},\"flags\":{flags},\"alignment\":{align},\"congruent\":{}}}", align <= 1 || file % align == address % align))
    }).collect();
    format!("[{}]", entries.join(","))
}

fn elf_metadata(bytes: &[u8]) -> String {
    if bytes.len() < 52 || !bytes.starts_with(b"\x7fELF") {
        return "null".into();
    }
    let section_offset = word(bytes, 32).unwrap();
    let section_count = half(bytes, 48).unwrap();
    let section_width = half(bytes, 46).unwrap();
    let mut sections = Vec::new();
    if section_width == 40 {
        let count = if section_count == 0 {
            usize::from(section_offset != 0)
        } else {
            usize::from(section_count).min(4096)
        };
        for index in 0..count {
            let Some(at) = (section_offset as usize).checked_add(index * 40) else {
                break;
            };
            let Some(end) = at.checked_add(40) else { break };
            let Some(raw) = bytes.get(at..end) else {
                break;
            };
            sections.push(format!("{{\"index\":{index},\"type\":{},\"flags\":{},\"address\":{},\"offset\":{},\"size\":{}}}",word(raw,4).unwrap(),word(raw,8).unwrap(),word(raw,12).unwrap(),word(raw,16).unwrap(),word(raw,20).unwrap()));
        }
    }
    let headers: Vec<_> = program_headers(bytes).into_iter().map(|header| {
        let [kind, offset, address, physical, file_size, memory_size, flags, alignment] = header;
        format!("{{\"type\":{kind},\"offset\":{offset},\"address\":{address},\"physical\":{physical},\"file_size\":{file_size},\"memory_size\":{memory_size},\"flags\":{flags},\"alignment\":{alignment}}}")
    }).collect();
    format!(
        "{{\"e_shoff\":{section_offset},\"e_shnum\":{section_count},\"e_shentsize\":{section_width},\"e_shstrndx\":{},\"e_phoff\":{},\"e_phnum\":{},\"load_segments\":{},\"program_headers\":[{}],\"sections\":[{}]}}",
        half(bytes, 50).unwrap(),
        word(bytes, 28).unwrap(),
        half(bytes, 44).unwrap(),
        elf_layout(bytes),
        headers.join(","),
        sections.join(",")
    )
}

fn json_string(value: &str) -> String {
    let mut result = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            c if c < ' ' => result.push_str(&format!("\\u{:04x}", c as u32)),
            c => result.push(c),
        }
    }
    result.push('"');
    result
}

fn demo_elf() -> Vec<u8> {
    let words: [u32; 8] = [
        0x2408_000a,
        0x2409_0000,
        0x0128_4821,
        0x2508_ffff,
        0x1d00_fffd,
        0,
        0x0120_1021,
        0x0000_000d,
    ];
    let mut bytes = vec![0; 0x100 + words.len() * 4];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    bytes[16..18].copy_from_slice(&2u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&8u16.to_le_bytes());
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
    bytes[24..28].copy_from_slice(&0x0010_0000u32.to_le_bytes());
    bytes[28..32].copy_from_slice(&52u32.to_le_bytes());
    bytes[40..42].copy_from_slice(&52u16.to_le_bytes());
    bytes[42..44].copy_from_slice(&32u16.to_le_bytes());
    bytes[44..46].copy_from_slice(&1u16.to_le_bytes());
    for (index, value) in [
        1u32,
        0x100,
        0x0010_0000,
        0x0010_0000,
        (words.len() * 4) as u32,
        (words.len() * 4) as u32,
        5,
        16,
    ]
    .iter()
    .enumerate()
    {
        bytes[52 + index * 4..56 + index * 4].copy_from_slice(&value.to_le_bytes());
    }
    for (index, word) in words.iter().enumerate() {
        bytes[0x100 + index * 4..0x104 + index * 4].copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

fn write_wav(path: &Path, samples: &[[i16; 2]]) -> Result<(), Box<dyn Error>> {
    let mut file = fs::File::create(path)?;
    let data_len = (samples.len() * 4) as u32;
    let file_len = 36 + data_len;
    file.write_all(b"RIFF")?;
    file.write_all(&file_len.to_le_bytes())?;
    file.write_all(b"WAVE")?;
    file.write_all(b"fmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&2u16.to_le_bytes())?;
    file.write_all(&48000u32.to_le_bytes())?;
    file.write_all(&(48000u32 * 4).to_le_bytes())?;
    file.write_all(&4u16.to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data_len.to_le_bytes())?;
    for sample in samples {
        file.write_all(&sample[0].to_le_bytes())?;
        file.write_all(&sample[1].to_le_bytes())?;
    }
    file.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{elf_metadata, json_string, pad_interval, parse_press, write_wav};
    use std::fs;

    #[test]
    fn parse_press_parses_buttons_and_ranges() {
        let p1 = parse_press("start@1000000").unwrap();
        assert_eq!(p1.mask, ps2::iop_sio2::buttons::START);
        assert_eq!(p1.start, 1_000_000);
        assert_eq!(p1.end, 21_000_000);

        let p2 = parse_press("cross@5000..8000").unwrap();
        assert_eq!(p2.mask, ps2::iop_sio2::buttons::CROSS);
        assert_eq!(p2.start, 5000);
        assert_eq!(p2.end, 8000);

        let p3 = parse_press("circle@100").unwrap();
        assert_eq!(p3.mask, ps2::iop_sio2::buttons::CIRCLE);

        assert!(parse_press("invalid@100").is_err());
        assert!(parse_press("start").is_err());
        assert!(parse_press("start@3..3").is_err());
        assert!(parse_press("start@5..4").is_err());
    }

    #[test]
    fn short_overlapping_presses_reach_the_wire_at_their_exact_edges() {
        use ps2::iop_sio2::buttons::{CROSS, START};
        let taps = ["start@7..10", "start@3..9", "cross@4..6"].map(|s| parse_press(s).unwrap());
        assert_eq!(pad_interval(&taps, 0, 20), (0xffff, 3));
        assert_eq!(pad_interval(&taps, 3, 20), (!START, 1));
        assert_eq!(pad_interval(&taps, 4, 20), (!(START | CROSS), 2));
        assert_eq!(pad_interval(&taps, 6, 20), (!START, 1));
        assert_eq!(pad_interval(&taps, 9, 20), (!START, 1));
        assert_eq!(pad_interval(&taps, 10, 20), (0xffff, 10));
    }

    #[test]
    fn metadata_of_rejected_elf_bounds_extreme_offsets_on_32_bit_hosts() {
        let mut bytes = vec![0; 52];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[28..32].copy_from_slice(&u32::MAX.to_le_bytes());
        bytes[32..36].copy_from_slice(&u32::MAX.to_le_bytes());
        bytes[42..44].copy_from_slice(&32u16.to_le_bytes());
        bytes[44..46].copy_from_slice(&u16::MAX.to_le_bytes());
        bytes[46..48].copy_from_slice(&40u16.to_le_bytes());
        bytes[48..50].copy_from_slice(&u16::MAX.to_le_bytes());
        let result = elf_metadata(&bytes);
        assert!(result.contains("\"load_segments\":[]"));
        assert!(result.contains("\"sections\":[]"));
        assert_eq!(elf_metadata(&bytes[..20]), "null");
    }

    #[test]
    fn json_strings_escape_controls_and_preserve_unicode() {
        assert_eq!(json_string("ą\n\t\0\\\""), "\"ą\\n\\t\\u0000\\\\\\\"\"");
    }

    #[test]
    fn write_wav_creates_standard_riff_wave_pcm_file() {
        let temp = std::env::temp_dir().join("ps2_test_audio.wav");
        let samples = vec![[100i16, -200i16], [300, -400]];
        write_wav(&temp, &samples).unwrap();
        let bytes = fs::read(&temp).unwrap();
        fs::remove_file(&temp).ok();
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 16); // PCM header size
        assert_eq!(u16::from_le_bytes(bytes[20..22].try_into().unwrap()), 1); // PCM format
        assert_eq!(u16::from_le_bytes(bytes[22..24].try_into().unwrap()), 2); // 2 channels
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), 48000); // 48 kHz
        assert_eq!(u16::from_le_bytes(bytes[34..36].try_into().unwrap()), 16); // 16-bit
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 8); // 2 samples * 4 bytes
        assert_eq!(i16::from_le_bytes(bytes[44..46].try_into().unwrap()), 100);
        assert_eq!(i16::from_le_bytes(bytes[46..48].try_into().unwrap()), -200);
    }
}
