#![allow(clippy::needless_range_loop)]
//! Boots a Saturn disc headless and reports what happened: where the CPUs are, which BIOS traps fired, what
//! addresses nothing answered. A tool for bringing the core up, not a player.
//!
//!     cargo run --release -p saturn --example run-saturn -- DISC.cue [--cycles N] [--sample N]
use saturn::Saturn;
use std::collections::BTreeMap;
use std::path::Path;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: run-saturn DISC [--cycles N] [--sample N]");
    let mut cycles: u64 = 28_636_360;
    let mut sample: u64 = 20_000;
    let mut dumps: Vec<(u32, u32)> = Vec::new();
    let mut finds: Vec<u32> = Vec::new();
    let mut presses: Vec<(u16, u64, u64)> = Vec::new();
    let mut state_in: Option<String> = None;
    let mut state_out: Option<String> = None;
    let mut watch_reg: Option<u32> = None;
    let mut trace_sr = false;
    let mut ppm: Option<String> = None;
    let mut ppm_every: u64 = 0;
    let mut wav: Option<String> = None;
    let mut audio: Vec<[i16; 2]> = Vec::new();
    let mut stop: Option<u32> = None;
    let mut watch: Option<u32> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--cycles" => cycles = args.next().unwrap().parse().unwrap(),
            "--sample" => sample = args.next().unwrap().parse().unwrap(),
            "--trace-sr" => trace_sr = true,
            // --watch ADDR: stop when the CPUs write the word at ADDR
            "--watch" => watch = Some(u32::from_str_radix(args.next().unwrap().trim_start_matches("0x"), 16).unwrap()),
            // --ppm-every CYCLES: with --ppm FILE, also write the picture to FILE.NNN.ppm every CYCLES
            "--ppm-every" => ppm_every = args.next().unwrap().parse().unwrap(),
            // --ppm FILE: write the last picture as a PPM
            "--ppm" => ppm = Some(args.next().unwrap()),
            // --wav FILE: write the sound made as a 44.1 kHz stereo WAV
            "--wav" => wav = Some(args.next().unwrap()),
            // --stop-unmapped ADDR: stop at the first unanswered access to ADDR (0 for any)
            "--stop-unmapped" => {
                stop = Some(u32::from_str_radix(args.next().unwrap().trim_start_matches("0x"), 16).unwrap());
            }
            // --watch-reg VALUE: stop when the master first holds VALUE in a register (after the CD block has logged
            // WATCH_AFTER_CD commands, if that is set)
            "--watch-reg" => watch_reg = Some(u32::from_str_radix(args.next().unwrap().trim_start_matches("0x"), 16).unwrap()),
            // --press BUTTON@FROM-TO: hold a button on pad 1 from cycle FROM to cycle TO (several allowed)
            "--press" => {
                let a = args.next().unwrap();
                let (name, span) = a.split_once('@').expect("BUTTON@FROM-TO");
                let (from, to) = span.split_once('-').expect("BUTTON@FROM-TO");
                use saturn::smpc::pad;
                let mask = match name {
                    "up" => pad::UP,
                    "down" => pad::DOWN,
                    "left" => pad::LEFT,
                    "right" => pad::RIGHT,
                    "a" => pad::A,
                    "b" => pad::B,
                    "c" => pad::C,
                    "x" => pad::X,
                    "y" => pad::Y,
                    "z" => pad::Z,
                    "l" => pad::L,
                    "r" => pad::R,
                    "start" => pad::START,
                    other => panic!("unknown button {other}"),
                };
                presses.push((mask, from.parse().unwrap(), to.parse().unwrap()));
            }
            // --state-in FILE: start from a saved state (the disc is put in and booted first); --state-out FILE: save the
            // state at the end of the run
            "--state-in" => state_in = Some(args.next().unwrap()),
            "--state-out" => state_out = Some(args.next().unwrap()),
            // --find VALUE: list the longword-aligned places in work RAM that hold VALUE at the end
            "--find" => finds.push(u32::from_str_radix(args.next().unwrap().trim_start_matches("0x"), 16).unwrap()),
            // --dump ADDR LEN: print memory as hex words at the end
            "--dump" => {
                let addr = u32::from_str_radix(args.next().unwrap().trim_start_matches("0x"), 16).unwrap();
                let len = args.next().unwrap().parse().unwrap();
                dumps.push((addr, len));
            }
            _ => panic!("unknown option {a}"),
        }
    }
    let disc = saturn::disc::open(Path::new(&path)).expect("disc");
    let mut s = Saturn::new();
    s.hw.cd.insert(Some(disc));
    if std::env::var_os("TRACKS").is_some() {
        for t in s.hw.cd.disc.as_ref().unwrap().tracks() {
            println!("track {} start {} end {} audio {}", t.number, t.start, t.end, t.audio);
        }
    }
    let header = s.boot().expect("boot");
    if let Some(f) = &state_in {
        let bytes = std::fs::read(f).expect("state file");
        if std::env::var_os("STATE_DEBUG").is_some() {
            // load the parts in the order the machine saves them and say which one is refused
            use savestate::State;
            let mut input = &bytes[..];
            let at = |name: &str, r: Result<(), savestate::BadState>, input: &[u8]| println!("  state part {name}: {} ({} bytes left)", if r.is_ok() { "ok" } else { "BAD" }, input.len());
            let r = s.cpu[0].load(&mut input);
            at("cpu0", r, input);
            let r = s.cpu[1].load(&mut input);
            at("cpu1", r, input);
            let hw = &mut s.hw;
            let r = hw.wram_l.load(&mut input);
            at("wram_l", r, input);
            let r = hw.wram_h.load(&mut input);
            at("wram_h", r, input);
            let r = hw.backup.load(&mut input);
            at("backup", r, input);
            let r = hw.chip.load(&mut input);
            at("chip", r, input);
            let r = hw.scu.load(&mut input);
            at("scu", r, input);
            let r = hw.smpc.load(&mut input);
            at("smpc", r, input);
            let r = hw.cd.load(&mut input);
            at("cd", r, input);
            let r = hw.scsp.load(&mut input);
            at("scsp", r, input);
            let r = hw.m68k.load(&mut input);
            at("m68k", r, input);
            return;
        }
        s.load_state(&bytes).expect("a state of this core");
        println!("state loaded from {f}");
    }
    if std::env::var_os("PROFILE").is_some() {
        s.hw.prof = Some([0; 6]);
    }
    let prof_start = saturn::machine::tsc();
    s.hw.stop_on_unmapped = stop;
    // WATCH_FROM=n: the --watch address is armed from cycle n on
    let watch_from: u64 = std::env::var("WATCH_FROM").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    s.hw.watch_write = if watch_from == 0 { watch } else { None };
    if std::env::var_os("READS").is_some() {
        s.hw.device_reads = Some(Default::default());
    }
    s.hw.cd.log = Some(Vec::new());
    if std::env::var_os("VDP1_LOG").is_some() {
        s.hw.vdp1_log = Some(Vec::new());
    }
    if std::env::var_os("SMPC_LOG").is_some() {
        s.hw.smpc.log = Some(Vec::new());
    }
    s.hw.scu.dma_log = Some(Vec::new());
    if std::env::var_os("VDP2_LOG").is_some() {
        s.hw.vdp2.write_log = Some(Vec::new());
    }
    println!("header: {header:x?}  area {}", s.hw.smpc.area);
    let mut pcs: [BTreeMap<u32, u32>; 2] = Default::default();
    let mut done = 0;
    let trace_after: Option<u64> = std::env::var("TRACE_AFTER").ok().and_then(|v| v.parse().ok());
    let mut last_sr = s.cpu[0].sr;
    let after_cd: usize = std::env::var("WATCH_AFTER_CD").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    while done < cycles {
        if trace_after.is_some_and(|t| done >= t) && s.trace_pcs.is_none() {
            s.trace_pcs = Some(Default::default());
            // RING=n also keeps the last n program counters in order
            if let Some(n) = std::env::var("RING").ok().and_then(|v| v.parse::<usize>().ok()) {
                s.pc_ring = Some((vec![0; n], 0));
            }
        }
        if s.hw.cd.log.as_ref().map_or(0, |l| l.len()) >= after_cd {
            s.watch_reg = s.watch_reg.or(watch_reg.take());
        }
        if !presses.is_empty() {
            let held = presses.iter().filter(|(_, from, to)| (*from..*to).contains(&done)).fold(0, |m, (b, _, _)| m | b);
            s.set_pad(0, held);
        }
        if watch_from != 0 && done >= watch_from && s.hw.watch_write.is_none() {
            s.hw.watch_write = watch;
        }
        // TRACE_VDP1=FROM-TO: print VDP1's state at every sample in a window of cycles
        if let Some((from, to)) = std::env::var("TRACE_VDP1").ok().and_then(|v| v.split_once('-').map(|(a, b)| (a.parse::<u64>().unwrap(), b.parse::<u64>().unwrap()))) {
            if (from..to).contains(&done) {
                let flag = s.peek32(0x0600_c914);
                println!("  v1 cycle {done} frame {} edsr {} busy {:?} fbcr {} ptmr {} counter {flag} pc {:#x}", s.hw.vdp2.frames, s.hw.vdp1.edsr, s.hw.vdp1.busy, s.hw.vdp1.fbcr, s.hw.vdp1.ptmr, s.cpu[0].pc);
            }
        }
        // FINE_AFTER=n: from cycle n on, step one cycle at a time (an instruction each)
        let step = if std::env::var("FINE_AFTER").ok().and_then(|v| v.parse::<u64>().ok()).is_some_and(|n| done >= n) { 1 } else { sample };
        s.run(step);
        if let Some((pc, before, after)) = s.reg_hit.take() {
            println!("register hit at pc {pc:08x} (cycle {done})\n  before {before:x?}\n  after  {after:x?}");
        }
        // STOP_INIT=1: stop at the first write to MINIT or SINIT
        if std::env::var_os("STOP_INIT").is_some() && s.hw.init_writes.iter().any(|&n| n > 0) {
            println!("stopped at cycle {done} by STOP_INIT (pc {:#x})", s.cpu[0].pc);
            break;
        }
        // STOP_CD=n: stop once the CD block has logged n commands (the cycle counts of the log are not the CPU's)
        if std::env::var("STOP_CD").ok().and_then(|v| v.parse::<usize>().ok()).is_some_and(|n| s.hw.cd.log.as_ref().is_some_and(|l| l.len() >= n)) {
            println!("stopped at cycle {done} by STOP_CD");
            break;
        }
        audio.append(&mut s.hw.scsp.out);
        if s.hw.unmapped_hit {
            println!("stopped at an unanswered access at cycle {done}");
            break;
        }
        if trace_sr && s.cpu[0].sr != last_sr {
            println!("  sr {:#05x} -> {:#05x} at pc {:#x} (cycle {done})", last_sr, s.cpu[0].sr, s.cpu[0].pc);
            last_sr = s.cpu[0].sr;
        }
        done += step;
        if let (Some(file), true) = (&ppm, ppm_every > 0 && done % ppm_every < sample) {
            let (w, h) = s.hw.vdp2.frame_size;
            let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
            for p in &s.hw.vdp2.frame {
                out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
            }
            std::fs::write(format!("{file}.{:03}.ppm", done / ppm_every), out).unwrap();
        }
        for id in 0..2 {
            *pcs[id].entry(s.cpu[id].pc).or_default() += 1;
        }
        if let Some(t) = s.last_trap.take() {
            println!("trap result at {done}: {t:?} (master pc {:#x})", s.cpu[0].pc);
            if let saturn::bios::Trap::Fault(_) = t {
                let sp = s.cpu[0].r[15];
                let at = s.peek32(sp);
                println!("  stacked pc {at:#x} sr {:#x}", s.peek32(sp + 4));
                let words: Vec<String> = (0..12).map(|i| format!("{:04x}", s.hw.read(0, at.wrapping_sub(8) + 2 * i, 2))).collect();
                println!("  code from {:#x}: {}", at - 8, words.join(" "));
                println!("  regs {:x?} pr {:#x}", s.cpu[0].r, s.cpu[0].pr);
                println!("  unanswered BIOS pointers called: {:x?}", s.hw.bios_unknown.iter().enumerate().filter(|(_, n)| **n > 0).map(|(i, n)| (0x0600_0200 + 4 * i, *n)).collect::<Vec<_>>());
                return;
            }
        }
    }
    for id in 0..2 {
        let cpu = &s.cpu[id];
        println!(
            "cpu{id}: pc {:#010x} sr {:#05x} sleeping {} r15 {:#x} pr {:#x}",
            cpu.pc, cpu.sr, cpu.sleeping, cpu.r[15], cpu.pr
        );
        let mut top: Vec<_> = pcs[id].iter().collect();
        top.sort_by(|a, b| b.1.cmp(a.1));
        println!("  most sampled pcs: {:x?}", &top[..top.len().min(8)]);
    }
    if let Some(file) = wav {
        let data: Vec<u8> = audio.iter().flat_map(|f| f.iter().flat_map(|v| v.to_le_bytes())).collect();
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&[1, 0, 2, 0]);
        out.extend_from_slice(&44100u32.to_le_bytes());
        out.extend_from_slice(&(44100u32 * 4).to_le_bytes());
        out.extend_from_slice(&[4, 0, 16, 0]);
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        std::fs::write(&file, out).unwrap();
        let peak = audio.iter().map(|f| f[0].unsigned_abs().max(f[1].unsigned_abs())).max().unwrap_or(0);
        println!("audio: {} samples, peak {peak}, written to {file}", audio.len());
    }
    if let Some(p) = s.hw.prof {
        let total = (saturn::machine::tsc() - prof_start).max(1);
        let pct = |v: u64| v as f64 * 100.0 / total as f64;
        let names = ["VDP2 lines", "VDP1 drawing", "sound (SCSP + 68000)", "SCU + SMPC ticks", "master SH-2 slices", "slave SH-2 slices"];
        let known: u64 = p.iter().sum();
        for (n, v) in names.iter().zip(p) {
            println!("  profile {n}: {:.1}%", pct(v));
        }
        println!("  profile (master slices include the devices ticked inside them: VDP2 lines, VDP1 drawing, sound, SCU/SMPC) other: {:.1}%", 100.0 - pct(known.min(total)));
    }
    if let Some(f) = &state_out {
        std::fs::write(f, s.save_state()).unwrap();
        println!("state written to {f}");
    }
    if let Some(file) = ppm {
        let (w, h) = s.hw.vdp2.frame_size;
        let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
        for p in &s.hw.vdp2.frame {
            out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
        }
        std::fs::write(&file, out).unwrap();
        println!("picture {w}x{h} written to {file}");
    }
    if let Some(log) = &s.hw.cd.log {
        println!("cd block commands: {}", log.len());
        for l in log.iter().take(60) {
            println!("  {l}");
        }
        if std::env::var_os("PLAYS").is_some() {
            // every command that starts a read or a play, with the sector it asks for
            for l in log.iter().filter(|l| l.split_once("] ").is_some_and(|(_, r)| r.starts_with("10") || r.starts_with("74") || r.starts_with("11"))) {
                println!("  play {l}");
            }
        }
        println!("  ... the last 30 that are not status polls:");
        let non: Vec<&String> = log.iter().filter(|l| !l.split_once("] ").is_some_and(|(_, r)| r.starts_with("0000 0000 0000 0000"))).collect();
        for l in &non[non.len().saturating_sub(30)..] {
            println!("  nonstatus {l}");
        }
        println!("  ... the last 25:");
        for l in log.iter().rev().take(25).rev() {
            println!("  last {l}");
        }
    }
    if let Some(log) = &s.hw.smpc.log {
        println!("smpc writes: {}", log.join("; ").chars().take(1500).collect::<String>());
    }
    if let Some(log) = &s.hw.scu.dma_log {
        println!("scu dmas: {}", log.len());
        for l in log.iter().take(12) {
            println!("  {l}");
        }
    }
    if let Some(log) = &s.hw.vdp2.write_log {
        let lo: u32 = std::env::var("VDP2_LOG").unwrap().parse().unwrap_or(0xe0);
        println!("vdp2 writes: {} total", log.len());
        if let Ok(from) = std::env::var("VDP2_LOG_RANGE") {
            let from: usize = from.parse().unwrap();
            let seq: Vec<String> = log[from..(from + 160).min(log.len())].iter().map(|(o, v)| format!("{o:x}={v:x}")).collect();
            println!("  writes from #{from}: {}", seq.join(" "));
        }
        for (i, (o, v)) in log.iter().enumerate().filter(|(_, (o, _))| *o >= lo && *o < lo + 8).take(40) {
            println!("  #{i} {o:03x} <- {v:04x}");
        }
    }
    if let Some(log) = &s.hw.vdp1_log {
        // the last 60 register writes: frame, register, value
        println!("vdp1 register writes: {}", log.len());
        for (f, o, v) in log.iter().rev().take(60).rev() {
            println!("  vdp1 frame {f} reg {o:02x} <- {v:04x}");
        }
    }
    if std::env::var_os("FORCE_VDP1").is_some() {
        // draw the command list once more, into the drawing buffer, to see what it holds
        s.hw.vdp1_draw();
        println!("forced VDP1 draw takes {:?} cycles (a frame is about {})", s.hw.vdp1.busy, 28_636_360 / 60);
    }
    if let Some(prefix) = std::env::var_os("VDP1_FB") {
        // the two frame buffers as 16-bit colours, 512 x 256 (RGB555 where the top bit is set)
        for (name, fb) in [("draw", &*s.hw.vdp1.fb[s.hw.vdp1.draw_fb]), ("front", s.hw.vdp1.front())] {
            let mut out = b"P6\n512 256\n255\n".to_vec();
            for c in fb.chunks(2) {
                let w = u16::from_be_bytes([c[0], c[1]]);
                let e = |v: u16| ((v & 31) << 3 | (v & 31) >> 2) as u8;
                out.extend_from_slice(&[e(w), e(w >> 5), e(w >> 10)]);
            }
            std::fs::write(format!("{}-{name}.ppm", prefix.to_string_lossy()), out).unwrap();
        }
    }
    if let Some(n) = std::env::var("VDP1_CMDS").ok().and_then(|v| v.parse::<usize>().ok()) {
        let mut at = 0usize;
        for i in 0..n {
            let w: Vec<u16> = (0..16).map(|k| u16::from_be_bytes([s.hw.vdp1.vram[at + 2 * k], s.hw.vdp1.vram[at + 2 * k + 1]])).collect();
            println!("  cmd {i:3} @{at:05x}: ctrl {:04x} link {:04x} pmod {:04x} colr {:04x} srca {:04x} size {:04x} A({},{}) B({},{}) C({},{}) D({},{}) grda {:04x}",
                w[0], w[1], w[2], w[3], w[4], w[5], w[6] as i16, w[7] as i16, w[8] as i16, w[9] as i16, w[10] as i16, w[11] as i16, w[12] as i16, w[13] as i16, w[14]);
            if w[0] & 0x8000 != 0 {
                break;
            }
            at = match (w[0] >> 12) & 3 { 0 => at + 32, 1 | 2 => w[1] as usize * 8, _ => at + 32 };
        }
    }
    if std::env::var_os("ALL_REGS").is_some() {
        for i in 0..s.hw.vdp2.regs.len() {
            if s.hw.vdp2.regs[i] != 0 {
                println!("  vdp2 reg {:03x} = {:04x}", i * 2, s.hw.vdp2.regs[i]);
            }
        }
    }
    {
        let r = &s.hw.vdp2.regs;
        println!(
            "vdp2: TVMD {:04x} BGON {:04x} CHCTLA {:04x} CHCTLB {:04x} RAMCTL {:04x} SPCTL {:04x} PRINA {:04x} PRINB {:04x} PRIR {:04x} PRISA {:04x} BKTAU {:04x} BKTAL {:04x} CCCTL {:04x} PLSZ {:04x} PNC0 {:04x} MPOFN {:04x}",
            r[0], r[0x10], r[0x14], r[0x15], r[7], r[0x70], r[0x7c], r[0x7d], r[0x7e], r[0x78], r[0x56], r[0x57], r[0x76], r[0x1d], r[0x18], r[0x1e]
        );
        let v1 = &s.hw.vdp1;
        let nz = |fb: &[u8]| fb.chunks(2).filter(|c| c[0] != 0 || c[1] != 0).count();
        println!("vdp1 fb non-zero words: draw {} front {}  prisa {:04x} {:04x} {:04x} {:04x}", nz(&v1.fb[v1.draw_fb][..]), nz(v1.front()), r[0x78], r[0x79], r[0x7a], r[0x7b]);
        println!(
            "vdp1: TVMR {:04x} FBCR {:04x} PTMR {:04x} EWDR {:04x} draw_fb {} edsr {:x} first cmd words {:04x?}",
            v1.tvmr, v1.fbcr, v1.ptmr, v1.ewdr, v1.draw_fb, v1.edsr,
            (0..16).map(|i| u16::from_be_bytes([v1.vram[2 * i], v1.vram[2 * i + 1]])).collect::<Vec<_>>()
        );
    }
    for v in finds {
        for (base, ram) in [(0x0020_0000u32, &s.hw.wram_l[..]), (0x0600_0000, &s.hw.wram_h[..])] {
            let hits: Vec<String> = ram
                .chunks_exact(4)
                .enumerate()
                .filter(|(_, w)| u32::from_be_bytes([w[0], w[1], w[2], w[3]]) == v)
                .map(|(i, _)| format!("{:08x}", base + i as u32 * 4))
                .collect();
            println!("find {v:#x} in {base:#x}: {}", hits.join(" "));
        }
    }
    for (addr, len) in dumps {
        let words: Vec<String> = (0..len).map(|i| format!("{:04x}", s.hw.read(0, addr + 2 * i, 2))).collect();
        println!("dump {addr:08x}: {}", words.join(" "));
    }
    {
        let nz = |b: &[u8]| b.iter().filter(|x| **x != 0).count();
        println!(
            "non-zero bytes: vdp2 vram {} cram {} vdp1 vram {} wram-l {} wram-h {} sound ram {}",
            nz(&s.hw.vdp2.vram[..]), nz(&s.hw.vdp2.cram[..]), nz(&s.hw.vdp1.vram[..]), nz(&s.hw.wram_l[..]), nz(&s.hw.wram_h[..]), nz(&s.hw.scsp.ram[..])
        );
    }
    for id in 0..2 {
        let c = &s.hw.chip[id];
        println!("cpu{id} dmac: sar {:x?} dar {:x?} tcr {:x?} chcr {:x?} dmaor {:x}", c.sar, c.dar, c.tcr_dma, c.chcr, c.dmaor);
    }
    println!("scu: ims {:#x} ist {:#x}", s.hw.scu.ims, s.hw.scu.ist);
    if let Some((ring, at)) = &s.pc_ring {
        // the last program counters in order, as runs of consecutive instructions, loops folded
        let ordered: Vec<u32> = ring[*at..].iter().chain(ring[..*at].iter()).copied().collect();
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for &pc in &ordered {
            match runs.last_mut() {
                Some(r) if pc == r.1 + 2 => r.1 = pc,
                _ => runs.push((pc, pc)),
            }
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i < runs.len() {
            let mut best = (1, 1);
            for period in 1..=4usize {
                let mut n = 1;
                while i + (n + 1) * period <= runs.len() && runs[i..i + period] == runs[i + n * period..i + (n + 1) * period] {
                    n += 1;
                }
                if n > 1 && n * period > best.0 * best.1 {
                    best = (period, n);
                }
            }
            let (period, n) = best;
            let text: Vec<String> = runs[i..i + period].iter().map(|(a, b)| format!("{a:x}-{b:x}")).collect();
            if n > 1 {
                out.push(format!("({})x{n}", text.join(" ")));
            } else {
                out.push(text.join(" "));
            }
            i += period * n;
        }
        println!("pc ring ({}): {}", ordered.len(), out.join(" "));
    }
    if let Some(t) = &s.trace_pcs {
        // runs of consecutive addresses, with the total count
        let mut runs: Vec<(u32, u32, u64)> = Vec::new();
        for (&pc, &n) in t {
            match runs.last_mut() {
                Some(r) if pc <= r.1 + 4 => {
                    r.1 = pc;
                    r.2 += u64::from(n);
                }
                _ => runs.push((pc, pc, u64::from(n))),
            }
        }
        if let Some(range) = std::env::var("PC_RANGE").ok().and_then(|v| v.split_once('-').map(|(a, b)| (u32::from_str_radix(a, 16).unwrap(), u32::from_str_radix(b, 16).unwrap()))) {
            for (pc, n) in t.range(range.0..=range.1) {
                println!("  pc {pc:08x}: {n}");
            }
        }
        println!("pc runs executed ({}):", runs.len());
        for (a, b, n) in runs.iter().take(60) {
            println!("  {a:08x}-{b:08x} {n}");
        }
    }
    if let Some(m) = &s.hw.device_reads {
        let mut v: Vec<_> = m.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1));
        println!("most read device addresses: {:x?}", &v[..v.len().min(12)]);
    }
    for id in 0..2 {
        let (tier, ftcsr, tcr, vcrc, iprb) = {
            let c = &s.hw.chip[id];
            (c.tier, c.ftcsr, c.tcr, c.vcrc, c.iprb)
        };
        let vbr = s.cpu[id].vbr;
        let handler = s.hw.read(0, vbr + 4 * ((vcrc >> 8) as u32 & 0x7f), 4);
        println!("cpu{id} frt: tier {tier:02x} ftcsr {ftcsr:02x} tcr {tcr:02x} vcrc {vcrc:04x} iprb {iprb:04x} vbr {vbr:08x} ici handler {handler:08x}");
    }
    println!("MINIT writes {} SINIT writes {}  slave FRT ftcsr {:02x} master FRT ftcsr {:02x}", s.hw.init_writes[0], s.hw.init_writes[1], s.hw.chip[1].ftcsr, s.hw.chip[0].ftcsr);
    println!("init writers (register, cpu): {:?}", s.hw.init_writers);
    println!("scu interrupts taken by vector: {:?}", s.hw.irq_counts.iter().enumerate().filter(|(_, n)| **n > 0).map(|(i, n)| (0x40 + i, *n)).collect::<Vec<_>>());
    println!("unanswered BIOS pointers called: {:x?}", s.hw.bios_unknown.iter().enumerate().filter(|(_, n)| **n > 0).map(|(i, n)| (0x0600_0200 + 4 * i, *n)).collect::<Vec<_>>());
    println!("int table: {:x?}", (0..14).map(|i| s.hw.read(0, 0x0600_0a00 + 4 * i, 4)).collect::<Vec<_>>());
    {
        let h = &s.hw;
        println!(
            "sound: cpu on {} pc {:#x} sr {:#x} | scsp SCIEB {:04x} SCIPD {:04x} MCIEB {:04x} MCIPD {:04x} MVOL {:04x} main_irq {}",
            h.sound_on, h.m68k.pc, h.m68k.sr, h.scsp.read16(0x41e), h.scsp.read16(0x420), h.scsp.read16(0x42a), h.scsp.read16(0x42c), h.scsp.read16(0x400), h.scsp.main_irq()
        );
        let ram = &h.scsp.ram;
        println!("sound ram head: {:02x?}", &ram[..32]);
        println!("sound ram 0x400: {:02x?}", &ram[0x400..0x440]);
        println!("m68k instructions run: {}", h.m68k.instructions);
    }
    println!("regs {:x?} gbr {:#x} vbr {:#x}", s.cpu[0].r, s.cpu[0].gbr, s.cpu[0].vbr);
    println!("slave on: {}  cd status {:#x}", s.hw.slave_on, s.hw.cd.hirq);
    let mut un: Vec<_> = s.hw.unmapped.iter().collect();
    un.sort_by(|a, b| b.1.cmp(a.1));
    for ((addr, write), n) in un.iter().take(40) {
        println!("  unmapped {} {addr:#010x} x{n}", if *write { "write" } else { "read " });
    }
}
