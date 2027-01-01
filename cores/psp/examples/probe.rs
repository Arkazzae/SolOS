//! A diagnostic run of a game, for finding what it stops at or why its picture is wrong:
//!
//!     cargo run --release --example probe -- GAME.iso INSTRUCTIONS STICK_DIR [SHOW]
//!
//! It boots the ISO with the built-in codecs, answers dialogs as a player would (OK, Yes, the first save
//! slot, the keyboard's initial text or "Sol"), and at the end prints the PSP clock, the error if the run
//! stopped, the SHOW (40) most called HLE functions, the last calls and the threads. Environment:
//!
//! - `INPUT=5000:start,5300:-,9000:cross+up` holds buttons from those PSP milliseconds on (`-` releases);
//!   `stick=X/Y` among them moves the analog stick (0-255, centred at 128).
//! - `FRAMES=DIR:MS` writes the LCD to DIR as a PPM every MS milliseconds of PSP time.
//! - `TRACE=sceMpeg,IoFileMgr` prints every call to libraries whose names contain one of these, with its
//!   arguments and result (paths for opens, stats and module loads, async results for I/O waits, the text a game
//!   writes to stdout or stderr).
//! - `GESTAT=1` prints the GE's draw, primitive and pixel counts and its target with each frame.
//! - `GEDUMP=US` decodes one display list enqueued after US microseconds of PSP time, from the GE state
//!   the list starts in, and prints each primitive with the state that colours it (vertex type and first
//!   colour, texture, blend, lighting, matrices and clip coordinates for 3D sprites).
//! - `WATCH=ADDR:US` (hex address) single-steps from US on and prints the PC and registers whenever the
//!   word at ADDR changes; `BREAK=PC,PC` prints the registers, the top of the stack and some VFPU vectors at those PCs.
//! - `IMPORTS=sceVideocodec,sceMpegbase` lists the loaded modules' imports from those libraries at the
//!   end, each marked ok or missing.
//! - `MEMDUMP=ADDR:LEN:FILE` (hex) writes guest memory to FILE at the end. Disassembled with
//!   `llvm-objcopy -I binary -O elf32-tradlittlemips` and `llvm-objdump -d --triple=mipsel`.
use psp::host::{console_crypto_host::ConsoleCryptoHost, iso, storage_fs::GameFs};
use psp::codecs::Codecs;
use std::io::Write;

const LIST_ENQUEUE: u32 = 0xab49_e76a;
const DRAW_SYNC: u32 = 0xb287_bd61;

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn hex(text: &str) -> u32 {
    u32::from_str_radix(text, 16).expect("a hex number")
}

fn text(psp: &psp::Psp, address: u32) -> String {
    let bytes = psp.memory().read_copy(address, 64).unwrap_or_default();
    bytes.iter().take_while(|&&b| b != 0).map(|&b| b as char).collect()
}

/// INPUT: queues each held button set at its PSP millisecond.
fn queue_input(psp: &mut psp::Psp, script: &str) {
    use psp::buttons as b;
    for item in script.split(',') {
        let (at, keys) = item.split_once(':').expect("MS:BUTTONS");
        let (mut held, mut stick) = (0, (128, 128));
        for key in keys.split('+') {
            if let Some((x, y)) = key.strip_prefix("stick=").and_then(|xy| xy.split_once('/')) {
                stick = (x.parse().expect("stick X"), y.parse().expect("stick Y"));
                continue;
            }
            held |= match key {
                "start" => b::START,
                "select" => b::SELECT,
                "cross" => b::CROSS,
                "circle" => b::CIRCLE,
                "square" => b::SQUARE,
                "triangle" => b::TRIANGLE,
                "up" => b::UP,
                "down" => b::DOWN,
                "left" => b::LEFT,
                "right" => b::RIGHT,
                "l" => b::L,
                "r" => b::R,
                _ => 0,
            };
        }
        assert!(psp.queue_input(at.parse::<u64>().unwrap() * 1000, held, stick.0, stick.1));
    }
}

/// GEDUMP: walks a display list (calls, returns, jumps, base) from `initial` GE registers and prints its
/// primitives.
fn dump_list(memory: &psp::Memory, start: u32, initial: [u32; 256]) {
    let mut reg = initial;
    let f24 = |value: u32| f32::from_bits(value << 8);
    let (mut world, mut view, mut proj) = ([0f32; 12], [0f32; 12], [0f32; 16]);
    let (mut wi, mut vi, mut pi) = (0, 0, 0);
    let (mut pc, mut base, mut stack) = (start & 0x0fff_ffff, 0u32, Vec::new());
    for _ in 0..200_000 {
        let Ok(word) = memory.read_u32(pc) else {
            println!("gedump: unreadable {pc:08x}");
            return;
        };
        let (cmd, arg) = ((word >> 24) as u8, word & 0xff_ffff);
        let target = ((reg[0x10] & 0x0f_0000) << 8) | arg;
        pc += 4;
        match cmd {
            0x08 => {
                pc = (target + base) & 0x0fff_fffc;
                continue;
            }
            0x0a => {
                stack.push(pc);
                pc = (target + base) & 0x0fff_fffc;
                continue;
            }
            0x0b => {
                let Some(back) = stack.pop() else {
                    println!("gedump: return from the top");
                    return;
                };
                pc = back;
                continue;
            }
            0x0c | 0x0f => {
                println!("gedump: end at {:08x}", pc - 4);
                return;
            }
            0x13 => base = ((reg[0x10] & 0x0f_0000) << 8) | arg,
            0x3a => wi = arg as usize,
            0x3b => {
                if wi < 12 {
                    world[wi] = f24(arg);
                }
                wi += 1;
            }
            0x3c => vi = arg as usize,
            0x3d => {
                if vi < 12 {
                    view[vi] = f24(arg);
                }
                vi += 1;
            }
            0x3e => pi = arg as usize,
            0x3f => {
                if pi < 16 {
                    proj[pi] = f24(arg);
                }
                pi += 1;
            }
            _ => {}
        }
        reg[cmd as usize] = arg;
        if cmd != 0x04 {
            continue;
        }
        let vertices = (((reg[0x10] & 0x0f_0000) << 8) | reg[0x01]).wrapping_add(base) & 0x0fff_ffff;
        let vtype = reg[0x12];
        let colour_format = (vtype >> 2) & 7;
        let texture_bytes = [0, 2, 4, 8][(vtype & 3) as usize];
        let offset = if colour_format == 7 { (texture_bytes + 3) & !3 } else { (texture_bytes + 1) & !1 };
        let colour = match colour_format {
            7 => memory.read_u32(vertices + offset).unwrap_or(0),
            4..=6 => u32::from(memory.read_u16(vertices + offset).unwrap_or(0)),
            _ => 0,
        };
        println!(
            "prim {:08x} type={} n={} vtype={vtype:06x} through={} colour={colour:08x} tme={} tex={:02x}{:06x} \
             tfmt={} tfunc={:06x} abe={} blend={:06x} fix={:06x}/{:06x} material={:06x}/{:02x} lte={} \
             ambient={:06x}/{:02x} matupd={:x} clear={:x} fbp={:06x} psm={} ate={:06x} zte={}",
            pc - 4,
            (arg >> 16) & 7,
            arg & 0xffff,
            (vtype >> 23) & 1,
            reg[0x1e] & 1,
            reg[0xa8] & 0xff,
            reg[0xa0],
            reg[0xc3],
            reg[0xc9],
            reg[0x21] & 1,
            reg[0xdf],
            reg[0xe0],
            reg[0xe1],
            reg[0x55],
            reg[0x58],
            reg[0x17] & 1,
            reg[0x5c],
            reg[0x5d],
            reg[0x53],
            reg[0xd3],
            reg[0x9c],
            reg[0xd2],
            reg[0xdb],
            reg[0x23] & 1,
        );
        // 3D float positions: where they land in clip space.
        if (vtype >> 23) & 1 == 0 && (vtype >> 7) & 3 == 3 && (vtype >> 5) & 3 == 0 && (vtype >> 9) & 3 == 0 {
            let colour_bytes = match colour_format {
                7 => 4,
                4..=6 => 2,
                _ => 0,
            };
            let position = (offset + colour_bytes + 3) & !3;
            let stride = position + 12;
            let m43 = |m: &[f32; 12], v: [f32; 4]| -> [f32; 4] {
                let mut out = [0.0, 0.0, 0.0, 1.0];
                for (row, value) in out.iter_mut().enumerate().take(3) {
                    *value = (0..4).map(|col| m[col * 3 + row] * v[col]).sum();
                }
                out
            };
            for n in 0..(arg & 0xffff).min(4) {
                let at = vertices + n * stride + position;
                let f = |o: u32| f32::from_bits(memory.read_u32(at + o).unwrap_or(0));
                let eye = m43(&view, m43(&world, [f(0), f(4), f(8), 1.0]));
                let clip: Vec<f32> = (0..4).map(|row| (0..4).map(|col| proj[col * 4 + row] * eye[col]).sum()).collect();
                println!("  v{n} ({:.3}, {:.3}, {:.3}) clip {clip:.3?}", f(0), f(4), f(8));
            }
        }
    }
    println!("gedump: too long");
}

/// Answers the dialog a host request asks for, as a player would.
fn answer(psp: &mut psp::Psp, kind: psp::HostRequestKind, token: u64) {
    use psp::msgdialog::{MessageButtons, MessageChoice};
    match kind {
        psp::HostRequestKind::Message => {
            let choice = match psp.pending_message().map(|m| m.buttons) {
                Some(MessageButtons::YesNo) => MessageChoice::Yes,
                Some(MessageButtons::Ok) => MessageChoice::Ok,
                _ => MessageChoice::Back,
            };
            println!("dialog: {:?} -> {choice:?}", psp.pending_message().map(|m| m.text.clone()));
            let _ = psp.respond_message(token, choice);
        }
        psp::HostRequestKind::Savedata => {
            let slot = psp.kernel().unwrap().savedata.awaiting_response().and_then(|r| r.slots.first().map(|s| s.name.clone()));
            let choice = match slot {
                Some(slot) => psp::savedata::SavedataChoice::Select { slot, overwrite_confirmed: true },
                None => psp::savedata::SavedataChoice::Cancel,
            };
            println!("savedata dialog -> {choice:?}");
            let _ = psp.respond_savedata(token, choice);
        }
        psp::HostRequestKind::Keyboard => {
            let request = psp.pending_keyboard().cloned().unwrap();
            let text = if request.initial.is_empty() { "Sol".to_string() } else { request.initial.clone() };
            println!("keyboard: {:?} {:?} -> {text:?}", request.description, request.initial);
            let _ = psp.respond_keyboard(token, Some(text));
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: probe GAME.iso INSTRUCTIONS STICK_DIR [SHOW]");
        std::process::exit(2);
    }
    let (path, budget, stick) = (&args[1], args[2].parse::<u64>().unwrap(), std::path::PathBuf::from(&args[3]));
    let show: usize = args.get(4).map_or(40, |n| n.parse().unwrap());
    let mut file = std::fs::File::open(path).unwrap();
    let program = iso::read_program(&mut file).unwrap();
    let mut psp = psp::Psp::boot_elf(&program.bytes).unwrap();
    std::fs::create_dir_all(&stick).unwrap();
    psp.attach_filesystem(Box::new(GameFs::open(path, &stick).unwrap())).unwrap();
    let key = stick.with_extension("key");
    psp.attach_console_crypto(Box::new(ConsoleCryptoHost::open(&stick, &key).unwrap())).unwrap();
    psp.attach_atrac_decoder(Box::new(Codecs)).unwrap();
    psp.attach_mpeg_decoder(Box::new(Codecs)).unwrap();
    psp.attach_mp3_decoder(Box::new(Codecs)).unwrap();
    if let Some(script) = env("INPUT") {
        queue_input(&mut psp, &script);
    }
    let frames = env("FRAMES").map(|f| {
        let (dir, ms) = f.split_once(':').expect("DIR:MS");
        std::fs::create_dir_all(dir).unwrap();
        (std::path::PathBuf::from(dir), ms.parse::<u64>().unwrap() * 1000)
    });
    let trace: Vec<String> = env("TRACE").map(|t| t.split(',').map(String::from).collect()).unwrap_or_default();
    let ge_stats = env("GESTAT").is_some();
    let mut gedump: Option<u64> = env("GEDUMP").map(|v| v.parse().unwrap());
    let watch: Option<(u32, u64)> = env("WATCH").map(|w| {
        let (address, from) = w.split_once(':').expect("ADDR:US");
        (hex(address), from.parse().unwrap())
    });
    let breaks: Vec<u32> = env("BREAK").map(|b| b.split(',').map(hex).collect()).unwrap_or_default();
    // Calls are traced from the kernel's record, so GEDUMP needs it too.
    let record = !trace.is_empty() || gedump.is_some();
    let (mut next_frame, mut done, mut seen, mut error) = (0, 0u64, 0u64, None);
    let (mut pending_dump, mut last_sync) = (None::<(u32, [u32; 256])>, [0u32; 256]);
    let (mut watched, mut hits) = (None, 0);
    while done < budget {
        if let Some((address, from)) = watch
            && psp.kernel().unwrap().clock_us >= from
        {
            let pc = psp.cpu().pc;
            let result = psp.run(1);
            done += 1;
            if breaks.contains(&psp.cpu().pc) {
                let cpu = psp.cpu();
                println!("break {:08x} us={} regs {:08x?}", cpu.pc, psp.kernel().unwrap().clock_us, &cpu.r[..32]);
                let stack: Vec<u32> = (0..8).map(|i| psp.memory().read_u32(cpu.r[29] + i * 4).unwrap_or(0)).collect();
                println!("  stack {stack:08x?}");
                for register in [0x00u8, 0x01, 0x02, 0x03, 0x08, 0x0a] {
                    let vector = cpu.vfpu.read_vector(register, 4).unwrap_or([0; 4]);
                    println!("  vfpu {register:02x}: {vector:08x?} = {:?}", vector.map(f32::from_bits));
                }
                hits += 1;
            }
            let value = psp.memory().read_u32(address).unwrap_or(0);
            if let Some(before) = watched
                && before != value
            {
                let cpu = psp.cpu();
                let word = psp.memory().read_u32(pc).unwrap_or(0);
                let us = psp.kernel().unwrap().clock_us;
                println!("watch {address:08x}: {before:08x} -> {value:08x} by pc={pc:08x} insn={word:08x} ra={:08x} us={us}", cpu.r[31]);
                println!("  regs {:08x?}", &cpu.r[..32]);
                hits += 1;
            }
            watched = Some(value);
            if result.is_err() || hits >= 40 {
                break;
            }
            continue;
        }
        let result = psp.run((if record { 2_000 } else { 1_000_000 }).min(budget - done));
        if record {
            let k = psp.kernel().unwrap();
            let total: u64 = k.call_counts().values().sum();
            let new = (total - seen) as usize;
            seen = total;
            let calls = k.calls();
            for call in calls.iter().skip(calls.len().saturating_sub(new)) {
                if call.nid == DRAW_SYNC {
                    last_sync = std::array::from_fn(|c| k.ge.command(c as u8) & 0xff_ffff);
                }
                if call.nid == LIST_ENQUEUE && gedump.is_some_and(|at| k.clock_us >= at) {
                    // The list enqueued before this one is complete now.
                    if let Some((list, initial)) = pending_dump.take() {
                        dump_list(psp.memory(), list, initial);
                        gedump = None;
                    } else {
                        pending_dump = Some((call.args[0], last_sync));
                    }
                }
                if !trace.iter().any(|t| call.library.contains(t.as_str())) {
                    continue;
                }
                let extra = if matches!(call.nid, 0x35db_d746 | 0xe23e_ec33 | 0x3251_ea56) {
                    let low = psp.memory().read_u32(call.args[1]).unwrap_or(0);
                    let high = psp.memory().read_u32(call.args[1].wrapping_add(4)).unwrap_or(0);
                    format!(" async={:#x}", (u64::from(high) << 32) | u64::from(low))
                } else if call.nid == 0x42ec_03ac && call.args[0] <= 2 {
                    // sceIoWrite to stdout or stderr: the game's own messages.
                    let bytes = psp.memory().read_copy(call.args[1], call.args[2].min(256) as usize).unwrap_or_default();
                    format!(" text={:?}", String::from_utf8_lossy(&bytes))
                } else if matches!(call.nid, 0x109f_50bc | 0x89aa_9906 | 0xace9_46e8 | 0xb29d_df9c | 0x977d_e386) {
                    format!(" path={:?}", text(&psp, call.args[0]))
                } else if call.library == "sceReg" && matches!(call.nid, 0x1d8a_762e | 0xd447_5aa8 | 0xc576_8d02 | 0x30be_0259) {
                    format!(" name={:?}", text(&psp, call.args[1]))
                } else {
                    String::new()
                };
                println!(
                    "trace us={} t={} {} {:#010x} {:08x?} -> {:#010x}{extra}",
                    k.clock_us, call.thread, call.library, call.nid, call.args, call.result
                );
            }
        }
        if let Some((dir, every)) = &frames {
            let now = psp.kernel().unwrap().clock_us;
            if now >= next_frame {
                next_frame = now + every;
                if ge_stats {
                    let ge = &psp.kernel().unwrap().ge;
                    let (stats, r) = (ge.stats(), |c: u8| ge.command(c) & 0xff_ffff);
                    println!(
                        "ge us={now} draws={} prims={} pixels={} fbp={:06x} fbw={:06x} psm={}",
                        stats.draw_calls, stats.primitives, stats.pixels, r(0x9c), r(0x9d), r(0xd2)
                    );
                }
                if let Ok(Some(frame)) = psp.frame() {
                    let mut out = std::fs::File::create(dir.join(format!("{:06}.ppm", now / 1000))).unwrap();
                    write!(out, "P6\n{} {}\n255\n", frame.width, frame.height).unwrap();
                    let rgb: Vec<u8> = frame.rgba.chunks_exact(4).flat_map(|p| p[..3].to_vec()).collect();
                    out.write_all(&rgb).unwrap();
                }
            }
        }
        match result {
            Ok(r) => {
                done += r.instructions.max(1);
                if let psp::StopReason::HostRequest { kind, token } = r.reason {
                    answer(&mut psp, kind, token);
                    continue;
                }
                if !matches!(r.reason, psp::StopReason::BudgetExhausted) {
                    println!("stop: {:?}", r.reason);
                    break;
                }
            }
            Err(e) => {
                error = Some(e.to_string());
                break;
            }
        }
    }
    if let Some(libraries) = env("IMPORTS") {
        // The imports of the loaded modules from these libraries, and whether the kernel has them.
        let wanted: Vec<&str> = libraries.split(',').collect();
        let mut seen = std::collections::BTreeSet::new();
        for import in psp.imports() {
            if wanted.iter().any(|w| import.library.contains(w)) && seen.insert((import.library.clone(), import.nid)) {
                let known = psp::kernel::Kernel::supports(import);
                println!("import {} {:#010x} {}", import.library, import.nid, if known { "ok" } else { "missing" });
            }
        }
    }
    if let Some(spec) = env("MEMDUMP") {
        let parts: Vec<&str> = spec.splitn(3, ':').collect();
        let (address, length) = (hex(parts[0]), hex(parts[1]) as usize);
        std::fs::write(parts[2], psp.memory().read_copy(address, length).unwrap()).unwrap();
    }
    let k = psp.kernel().unwrap();
    let mut counts: Vec<_> = k.call_counts().iter().collect();
    counts.sort_by(|a, b| b.1.cmp(a.1));
    for ((library, nid), count) in counts.iter().take(show) {
        println!("count {count:>8} {library} {nid:#010x}");
    }
    for call in k.calls().iter().rev().take(show).rev() {
        println!("call t={} {} {:#010x} {:08x?} -> {:#010x}", call.thread, call.library, call.nid, call.args, call.result);
    }
    for t in k.threads() {
        println!("thread {} {:?} entry={:#010x} {:?}", t.id, t.name, t.entry, t.state);
    }
    println!("clock_us={} instructions={} pc={:#010x}", k.clock_us, psp.instructions(), psp.cpu().pc);
    if let Some(e) = error {
        println!("error: {e}");
        let r = &psp.cpu().r;
        println!("args a0..a3={:08x} {:08x} {:08x} {:08x} ra={:08x}", r[4], r[5], r[6], r[7], r[31]);
        println!("regs {:08x?}", &r[..32]);
    }
}
