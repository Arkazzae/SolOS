//! Boots a GD-ROM CHD and runs it, then reports where the CPU is and what the game asked of the hardware that
//! is not modelled yet.
//!
//!     cargo run --release -p dreamcast --example run-dreamcast -- game.chd [million-cycles] [hex-address ...]
//!
//! Each address after the cycles is disassembled (48 instructions) at the end of the run.

use disc::ChdDisc;
use dreamcast::disasm::disassemble;
use dreamcast::{Bus, Dreamcast};

#[path = "../chd.rs"]
mod chd;
use chd::Chd;

fn show(dc: &mut Dreamcast, from: u32, count: u32) {
    for i in 0..count {
        let pc = from + 2 * i;
        let op = dc.m.fetch(pc).unwrap_or(0);
        let text = disassemble(op, pc, |a| dc.m.read32(a).ok());
        println!("  {pc:08x}  {op:04x}  {text}");
    }
}

#[derive(Clone, Copy)]
enum Control {
    Button(u16),
    Right,
    Left,
}

/// DC_PRESS=NAME@from:length,... holds a button (START, A, B, X, Y, UP, DOWN, LEFT, RIGHT) or a trigger (R, L) of
/// pad 1 from `from` million cycles for `length` million.
fn presses() -> Vec<(Control, u64, u64)> {
    use dreamcast::maple::*;
    let mut out = Vec::new();
    for item in std::env::var("DC_PRESS").unwrap_or_default().split(',').filter(|s| !s.is_empty()) {
        let (name, times) = item.split_once('@').unwrap();
        let (from, length) = times.split_once(':').unwrap();
        let control = match name {
            "START" => Control::Button(START),
            "A" => Control::Button(A),
            "B" => Control::Button(B),
            "X" => Control::Button(X),
            "Y" => Control::Button(Y),
            "UP" => Control::Button(UP),
            "DOWN" => Control::Button(DOWN),
            "LEFT" => Control::Button(LEFT),
            "RIGHT" => Control::Button(RIGHT),
            "R" => Control::Right,
            "L" => Control::Left,
            other => panic!("DC_PRESS: no control called {other}"),
        };
        out.push((control, from.parse().unwrap(), length.parse().unwrap()));
    }
    out
}

/// The pad as the presses say it is `now` million cycles in.
fn pad_at(presses: &[(Control, u64, u64)], now: u64) -> dreamcast::maple::Pad {
    let mut pad = dreamcast::maple::Pad { connected: true, ..Default::default() };
    for (control, from, length) in presses {
        if now >= *from && now < from + length {
            match control {
                Control::Button(mask) => pad.buttons |= mask,
                Control::Right => pad.right_trigger = 255,
                Control::Left => pad.left_trigger = 255,
            }
        }
    }
    pad
}

/// Writes the card of `DC_VMU` back to its file.
fn save_card(dc: &Dreamcast) {
    if let (Ok(path), Some(card)) = (std::env::var("DC_VMU"), &dc.m.vmus[0])
        && path.contains('/')
    {
        std::fs::write(&path, &card.data).unwrap();
        println!("memory card: {} free blocks, {} to {path}", card.free_blocks(), if card.dirty { "written" } else { "unchanged, saved" });
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: run-dreamcast game.chd [million-cycles] [hex-address ...]");
    let millions: u64 = args.next().map(|s| s.parse().unwrap()).unwrap_or(200);
    let dumps: Vec<u32> = args.map(|a| u32::from_str_radix(a.trim_start_matches("0x"), 16).unwrap()).collect();
    let mut dc = Dreamcast::new();
    dc.skip_idle = std::env::var_os("DC_NO_IDLE").is_none();
    // DC_FAST=1 stops counting every register access (the lists at the end of a run stay empty): faster.
    dc.m.trace_io = std::env::var_os("DC_FAST").is_none();
    if let Ok(b) = std::env::var("DC_DEBUG_BOX") {
        let n: Vec<f32> = b.split(',').map(|v| v.parse().unwrap()).collect();
        dc.m.pvr.debug_box = Some(([n[0], n[1], n[2], n[3]], n.get(4).map_or(8, |v| *v as u32)));
    }
    if let Ok(spec) = std::env::var("DC_WATCH") {
        let (lo, hi) = spec.split_once(',').unwrap();
        dc.m.vram_watch = Some((u32::from_str_radix(lo, 16).unwrap(), u32::from_str_radix(hi, 16).unwrap()));
    }
    if let Ok(spec) = std::env::var("DC_RWATCH") {
        let (lo, hi) = spec.split_once(',').unwrap();
        dc.m.ram_watch = Some((u32::from_str_radix(lo, 16).unwrap(), u32::from_str_radix(hi, 16).unwrap()));
    }
    if let Ok(spec) = std::env::var("DC_AWATCH") {
        let (lo, hi) = spec.split_once(',').unwrap();
        dc.m.aram_watch = Some((u32::from_str_radix(lo, 16).unwrap(), u32::from_str_radix(hi, 16).unwrap()));
    }
    if let Ok(from) = std::env::var("DC_AFROM") {
        dc.m.aram_watch_from = from.parse::<u64>().unwrap() * 1_000_000;
    }
    if let Ok(v) = std::env::var("DC_SKIP") {
        dc.m.pvr.skip_lists = v.parse().unwrap();
    }
    if let Ok(spec) = std::env::var("DC_PIXEL") {
        let (x, y) = spec.split_once(',').unwrap();
        dc.m.pvr.debug_pixel = Some((x.parse().unwrap(), y.parse().unwrap()));
    }
    // DC_ROW=x0:x1,y lists every draw on that stretch of a row in the last render of a DC_FRAMES run.
    dc.m.pvr.debug_usage = std::env::var_os("DC_USAGE").is_some() || std::env::var_os("DC_ADDRS").is_some();
    // DC_JIT=1 runs the SH-4 recompiler (on a 64-bit ARM host).
    dc.jit.enabled = std::env::var_os("DC_JIT").is_some();
    if dc.jit.enabled {
        // The blocks run chained, so the slice (the turn of the devices and the interrupts) can be longer.
        dc.slice = 256;
    }
    // DC_SLICE=n: cycles between the times the CPU looks at interrupts and the devices catch up (default 32).
    if let Some(n) = std::env::var("DC_SLICE").ok().and_then(|v| v.parse().ok()) {
        dc.slice = n;
    }
    // DC_ASYNC=1 draws each picture on another thread while the CPU goes on.
    dc.m.async_render = std::env::var_os("DC_ASYNC").is_some();
    // DC_THREADS=n draws each picture on n threads (rows are split into bands).
    dc.m.pvr.threads = std::env::var("DC_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    if let Ok(spec) = std::env::var("DC_ROW") {
        let (xs, y) = spec.split_once(',').unwrap();
        let (x0, x1) = xs.split_once(':').unwrap();
        dc.m.pvr.debug_row = Some((x0.parse().unwrap(), x1.parse().unwrap(), y.parse().unwrap()));
    }
    if let Ok(spec) = std::env::var("DC_TEXDUMP") {
        let (tcw, path) = spec.split_once(':').unwrap();
        dc.m.pvr.debug_tcw = Some((u32::from_str_radix(tcw, 16).unwrap(), path.to_string()));
    }
    dc.m.pvr.debug = std::env::var("DC_DEBUG_STRIPS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    dc.set_pad(0, dreamcast::maple::Pad { connected: true, ..Default::default() });
    // DC_VMU=path puts a memory card in slot 1 of port A: the image at `path` when there is one (131072 bytes),
    // a freshly formatted card when not, and the card is written back to `path` at the end of the run. A value
    // that is not a path ("1") gives a card that is not saved.
    if let Ok(path) = std::env::var("DC_VMU") {
        let mut card = dreamcast::maple::Vmu::formatted();
        if let Ok(data) = std::fs::read(&path)
            && data.len() == card.data.len()
        {
            card.data = data;
        }
        dc.m.vmus[0] = Some(card);
    }
    let info = dc.boot(Box::new(Chd(Box::new(ChdDisc::open(path).unwrap())))).unwrap();
    println!("{} ({}), boots {}", info.title, info.product, info.boot_file);
    // The calls the program makes in its first instructions, in order of first appearance.
    if let Some(n) = std::env::var("DC_TRACE_CALLS").ok().and_then(|v| v.parse::<u32>().ok()) {
        let mut seen = std::collections::BTreeSet::new();
        let mut order = Vec::new();
        // DC_TRACE_FROM=cycle runs up to that cycle before it starts looking.
        if let Some(from) = std::env::var("DC_TRACE_FROM").ok().and_then(|v| v.parse::<u64>().ok()) {
            while dc.m.cycles < from {
                dc.run(1000);
            }
        }
        // DC_MIX=count counts the instructions the program runs (by the top nibble, with the branches, loads and
        // stores and the floating-point ones told apart) for that many instructions from DC_TRACE_FROM on.
        if let Some(count) = std::env::var("DC_MIX").ok().and_then(|v| v.parse::<u64>().ok()) {
            let presses = presses();
            if let Some(from) = std::env::var("DC_TRACE_FROM").ok().and_then(|v| v.parse::<u64>().ok()) {
                while dc.m.cycles < from {
                    dc.set_pad(0, pad_at(&presses, dc.m.cycles / 1_000_000));
                    dc.run(1_000_000);
                }
            }
            let mut classes = std::collections::BTreeMap::<&str, u64>::new();
            let mut by_op = std::collections::BTreeMap::<u16, u64>::new();
            let mut modes = std::collections::BTreeMap::<u32, u64>::new();
            for n in 0..count {
                if n % 10_000 == 0 {
                    dc.set_pad(0, pad_at(&presses, dc.m.cycles / 1_000_000));
                }
                let op = dc.m.fetch(dc.cpu.pc).unwrap_or(0);
                let class = match op >> 12 {
                    0xF => "floating point",
                    0x1 | 0x5 => "load/store with displacement",
                    0x6 if op & 15 < 7 && op & 15 != 3 => "load (mov @Rm)",
                    0x2 if op & 15 < 3 || (op & 15) >= 4 && (op & 15) <= 6 => "store (mov Rm,@Rn)",
                    0x8 if op >> 8 & 15 >= 9 => "conditional branch",
                    0xA | 0xB => "bra/bsr",
                    0x4 if op & 0xFF == 0x0B || op & 0xFF == 0x2B => "jsr/jmp",
                    0x0 if op == 0x000B => "rts",
                    0x9 | 0xD => "pc-relative load",
                    0xE => "mov #imm",
                    0x7 => "add #imm",
                    0x3 => "compare/arith (3nm_)",
                    0x2 => "logic/other (2nm_)",
                    0x6 => "6nm_ (mov/neg/ext)",
                    0x4 => "shifts/system (4n__)",
                    0x0 => "0n__ (mul/mov.x @(r0)/system)",
                    0xC => "gbr/logic imm",
                    _ => "other",
                };
                *classes.entry(class).or_default() += 1;
                *by_op.entry(op).or_default() += 1;
                if op >> 12 == 0xF {
                    *modes.entry(dc.cpu.fpscr & 0x0038_0003).or_default() += 1;
                }
                dc.run(1);
            }
            let mut v: Vec<_> = classes.into_iter().collect();
            v.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
            for (c, n) in &v {
                println!("  {:5.1}%  {c}", *n as f64 * 100.0 / count as f64);
            }
            let mut top: Vec<_> = by_op.into_iter().collect();
            top.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
            let fpu: Vec<_> = top.iter().filter(|(op, _)| op >> 12 == 0xF).take(40).map(|(op, n)| format!("{op:04x}:{:.2}%", *n as f64 * 100.0 / count as f64)).collect();
            println!("most common floating-point opcodes: {fpu:?}");
            println!("FPSCR (PR, SZ, FR and the rounding mode) at the floating-point instructions: {:x?}", modes);
            println!("most common opcodes: {:?}", top.iter().take(30).map(|(op, n)| format!("{op:04x}:{:.1}%", *n as f64 * 100.0 / count as f64)).collect::<Vec<_>>());
            return;
        }
        // DC_BREAK=address stops at the first time the program reaches it and prints the registers and what looks
        // like return addresses on the stack.
        if let Some(at) = std::env::var("DC_BREAK").ok().and_then(|v| u32::from_str_radix(&v, 16).ok()) {
            for _ in 0..200_000_000u64 {
                if dc.cpu.pc == at {
                    break;
                }
                dc.run(1);
            }
            let regs: Vec<String> = dc.cpu.r.iter().map(|v| format!("{v:x}")).collect();
            println!("at {:#x}, cycle {}: r0-r15 {}  pr {:x}", dc.cpu.pc, dc.m.cycles, regs.join(" "), dc.cpu.pr);
            let sp = dc.cpu.r[15];
            let stack: Vec<String> = (0..96)
                .map(|i| dc.m.read32(sp + 4 * i).unwrap_or(0))
                .filter(|v| (0x0C01_0000..0x0C20_0000).contains(v) && v & 1 == 0)
                .map(|v| format!("{v:x}"))
                .collect();
            println!("stack: {}", stack.join(" "));
            return;
        }
        // DC_TRACE_INSNS=count prints that many instructions from there, with the registers they leave.
        if let Some(count) = std::env::var("DC_TRACE_INSNS").ok().and_then(|v| v.parse::<u32>().ok()) {
            for _ in 0..count {
                let (pc, op) = (dc.cpu.pc, dc.m.fetch(dc.cpu.pc).unwrap_or(0));
                let text = disassemble(op, pc, |a| dc.m.read32(a).ok());
                dc.run(1);
                let regs: Vec<String> = dc.cpu.r.iter().map(|v| format!("{v:x}")).collect();
                println!("{pc:08x}  {op:04x}  {text:<34} {}", regs.join(" "));
            }
            return;
        }
        for _ in 0..n {
            let (pc, op) = (dc.cpu.pc, dc.m.fetch(dc.cpu.pc).unwrap_or(0) as u32);
            let target = match op {
                o if o & 0xF0FF == 0x400B => Some(dc.cpu.r[(o >> 8) as usize & 15]),
                o if o >> 12 == 0xB => Some(pc.wrapping_add(4).wrapping_add((((o << 20) as i32) >> 19) as u32)),
                o if o & 0xF0FF == 0x0003 => Some(pc.wrapping_add(4).wrapping_add(dc.cpu.r[(o >> 8) as usize & 15])),
                _ => None,
            };
            if let Some(t) = target
                && seen.insert(t)
            {
                order.push((dc.m.cycles, pc, t));
            }
            dc.run(1);
        }
        for (cycle, from, to) in order {
            println!("  cycle {cycle:9}: call from {from:08x} to {to:08x}");
        }
        return;
    }
    // DC_FRAMES=dir:every:count saves the picture as dir/NNN.ppm every `every` million cycles, `count` times.
    if let Ok(spec) = std::env::var("DC_FRAMES") {
        let parts: Vec<&str> = spec.split(':').collect();
        let (dir, every, count): (&str, u64, u32) = (parts[0], parts[1].parse().unwrap(), parts[2].parse().unwrap());
        let presses = presses();
        std::fs::create_dir_all(dir).unwrap();
        let started = std::time::Instant::now();
        let step = 5u64;
        let mut now = 0u64;
        for n in 0..count {
            for _ in 0..every / step {
                dc.set_pad(0, pad_at(&presses, now));
                dc.run(step * 1_000_000);
                now += step;
            }
            let pic = dc.m.picture();
            let mut out = format!("P6\n{} {}\n255\n", pic.width, pic.height).into_bytes();
            for px in &pic.pixels {
                out.extend_from_slice(&[(px >> 16) as u8, (px >> 8) as u8, *px as u8]);
            }
            std::fs::write(format!("{dir}/{n:03}.ppm"), out).unwrap();
            println!("idle {}M", dc.idle_cycles / 1_000_000);
            println!("last condition {:x?}", dc.m.maple_last);
            for (pc, addr, size, value, cycle) in dc.m.vram_watch_log.drain(..) {
                println!("  vram write at {addr:#x} ({size} bytes, {value:#x}) by pc {pc:#010x} at cycle {cycle}");
            }
            if std::env::var_os("DC_ADDRS").is_some() {
                for (a, words) in &dc.m.pvr.addr_words {
                    if words.len() > 1 {
                        println!("texture address {:#x} used with {:x?}", a * 8, words);
                    }
                }
            }
            if std::env::var_os("DC_USAGE").is_some() {
                for (list, strips) in dc.m.ta.strips.iter().enumerate() {
                    let shadow = strips.iter().filter(|s| s.header.pcw >> 7 & 1 == 1).count();
                    let volume = strips.iter().filter(|s| s.header.pcw >> 6 & 1 == 1).count();
                    println!("list {list}: {} strips, {shadow} with the shadow bit, {volume} with two volumes", strips.len());
                }
                for (n, v) in dc.m.ta.volumes[0].iter().enumerate() {
                    println!("volume header {n}: instruction {} cull {} depth-bits {:#x} last {} triangles {}", v.isp >> 29, v.isp >> 27 & 3, v.isp & 0x07FF_FFFF, v.last, v.triangles.len());
                }
                println!("render targets (address, width, height, format): {:x?}", dc.m.pvr.targets);
                println!("texture use (format, vq, mip, shading, offset, bit26): {:?}", dc.m.pvr.usage);
            }
            if let Ok(spec) = std::env::var("DC_VRAMDUMP") {
                // addr:len:path, saved after the last frame.
                if n + 1 == count {
                    let parts: Vec<&str> = spec.split(':').collect();
                    let (at, len) = (usize::from_str_radix(parts[0], 16).unwrap(), usize::from_str_radix(parts[1], 16).unwrap());
                    std::fs::write(parts[2], &dc.m.vram[at..at + len]).unwrap();
                }
            }
            println!("  {:.1} s of wall time so far, {:.2}x the console's speed (the CPU waited {:.1} s for drawing, which took {:.1} s; sound chip {:.1} s)", started.elapsed().as_secs_f64(), now as f64 / 200.0 / started.elapsed().as_secs_f64(), dc.m.time_render.as_secs_f64(), dc.m.time_render_work.as_secs_f64(), dc.m.time_aica.as_secs_f64());
            if dc.jit.enabled {
                println!("  recompiler: {:?}; helper calls (read, write, pref, interp, fpu): {:?}", dc.jit.stats, dreamcast::jit::HELPER_CALLS.iter().map(|c| c.load(std::sync::atomic::Ordering::Relaxed)).collect::<Vec<_>>());
            }
            // FNV-1a over the picture: a refactor of the renderer that must not change a pixel keeps these.
            let hash = pic.pixels.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, p| (h ^ *p as u64).wrapping_mul(0x0000_0100_0000_01b3));
            println!("frame {n} at {now}M: {}x{}, {} triangles, {} pixels drawn, {} renders, picture {hash:016x}", pic.width, pic.height, dc.m.pvr.triangles, dc.m.pvr.pixels, dc.m.renders);
        }
        for line in &dc.m.pvr.debug_log {
            println!("  row: {line}");
        }
        save_card(&dc);
        return;
    }
    // DC_WAV=path:millions runs that many million cycles (with the DC_PRESS presses) and writes the sound as a 44.1 kHz
    // stereo WAV.
    if let Ok(spec) = std::env::var("DC_WAV") {
        let (path, millions) = spec.split_once(':').unwrap();
        let mut samples: Vec<i16> = Vec::new();
        let presses = presses();
        for step in 0..millions.parse::<u64>().unwrap() / 10 {
            dc.set_pad(0, pad_at(&presses, step * 10));
            dc.run(10_000_000);
            samples.extend(dc.take_audio());
        }
        let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        let mut out = Vec::new();
        let bytes = samples.len() as u32 * 2;
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + bytes).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&44100u32.to_le_bytes());
        out.extend_from_slice(&(44100u32 * 4).to_le_bytes());
        out.extend_from_slice(&4u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&bytes.to_le_bytes());
        for s in &samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(path, out).unwrap();
        save_card(&dc);
        println!(
            "{} sound samples ({:.1} s), peak {peak}, {} voices playing, {} key-ons, ARM at {:#x}, {} ARM register writes",
            samples.len() / 2,
            samples.len() as f64 / 88200.0,
            dc.m.aica.s.sgc.playing(),
            dc.m.aica.s.sgc.keyons,
            dc.m.aica.arm.r[15],
            dc.m.aica.s.arm_writes
        );
        let top = |h: &std::collections::BTreeMap<u32, u32>| {
            let mut v: Vec<_> = h.iter().map(|(a, n)| (*n, *a)).collect();
            v.sort_by(|a, b| b.cmp(a));
            v.truncate(14);
            v.into_iter().map(|(n, a)| format!("{a:#x}:{n}")).collect::<Vec<_>>().join(" ")
        };
        for (pc, addr, size, value, cycle) in dc.m.vram_watch_log.drain(..) {
            println!("  write at {addr:#x} ({size} bytes, {value:#x}) by pc {pc:#010x} at cycle {cycle}");
        }
        println!("ARM register writes: {}", top(&dc.m.aica.s.arm_write_hist));
        println!("ARM register reads: {}", top(&dc.m.aica.s.arm_read_hist));
        let mut sh4: Vec<_> = dc.m.touched.iter().filter(|(a, _)| (0x0070_0000..0x0070_8000).contains(*a)).map(|(a, x)| (x.reads + x.writes, *a, x.reads, x.writes, x.last_write)).collect();
        sh4.sort_by(|a, b| b.cmp(a));
        println!("SH-4 AICA register accesses (total, addr, reads, writes, last write):");
        for (n, a, r, w, v) in sh4.iter().take(14) {
            println!("   {a:#x}: {n} ({r} reads, {w} writes, last {v:#x})");
        }
        return;
    }
    // DC_VRAM=hexaddress:length:path:run saves video RAM bytes after running `run` million cycles.
    if let Ok(spec) = std::env::var("DC_VRAM") {
        let parts: Vec<&str> = spec.split(':').collect();
        dc.run(parts[3].parse::<u64>().unwrap() * 1_000_000);
        let at = usize::from_str_radix(parts[0], 16).unwrap();
        let len = usize::from_str_radix(parts[1], 16).unwrap();
        std::fs::write(parts[2], &dc.m.vram[at..at + len]).unwrap();
        println!("wrote {len:#x} bytes of video RAM from {at:#x}");
        return;
    }
    let started = std::time::Instant::now();
    let stop = dc.run(millions * 1_000_000);
    let secs = started.elapsed().as_secs_f64();
    save_card(&dc);
    if dc.jit.enabled {
        println!("recompiler: {:?}; helper calls (read, write, pref, interp, fpu): {:?}", dc.jit.stats, dreamcast::jit::HELPER_CALLS.iter().map(|c| c.load(std::sync::atomic::Ordering::Relaxed)).collect::<Vec<_>>());
        for line in &dc.jit.dropped {
            println!("  {line}");
        }
    }
    println!("{stop:?} after {} million cycles in {secs:.2} s ({:.1} MHz)", dc.m.cycles / 1_000_000, dc.m.cycles as f64 / secs / 1e6);
    println!("PC {:#010x} PR {:#010x} SR {:#010x} R15 {:#010x} VBR {:#010x}", dc.cpu.pc, dc.cpu.pr, dc.cpu.sr, dc.cpu.r[15], dc.cpu.vbr);
    println!("frames {}  ISTNRM {:#x}", dc.m.holly.frames, dc.m.holly.istnrm);
    println!("BIOS calls (vector, function): {:?}", dc.m.bios.calls);
    println!("GD-ROM commands: {:x?}; the last: {:x?}; the last that failed: {:x?}", dc.m.bios.commands, dc.m.bios.recent, dc.m.bios.failed);
    println!("interrupts taken (INTEVT): {:x?}", dc.interrupts);
    for (i, l) in dc.m.maple_lists.iter().enumerate().take(3) {
        println!("Maple list {i}: {:x?}", &l[..l.len().min(40)]);
    }
    for (command, payload, reply, at) in &dc.m.maple_card_log {
        println!("  card: command {command:#x} {payload:x?} -> {reply:x?} (parameters at {at:#x})");
    }
    println!("Maple commands (port, command, recipient): {:x?}; last condition {:x?}", dc.m.maple_commands, dc.m.maple_last);
    println!(
        "AICA: ARM {} at {:#010x} in mode {:#x}, {} samples, {} register writes by the ARM",
        if dc.m.aica.arm_running() { "running" } else { "held" },
        dc.m.aica.arm.r[15],
        dc.m.aica.arm.mode(),
        dc.m.aica.s.samples,
        dc.m.aica.s.arm_writes
    );
    println!(
        "TA: {} packets ({} bad), lists {:?} words; {} channel 2 DMAs, {} renders",
        dc.m.ta.packets,
        dc.m.ta.bad,
        dc.m.ta.lists.iter().map(Vec::len).collect::<Vec<_>>(),
        dc.m.ch2_dmas,
        dc.m.renders
    );
    // Words on the stack that look like return addresses (into the game's code), nearest first.
    let sp = dc.cpu.r[15];
    let mut returns = Vec::new();
    for i in 0..256 {
        let w = dc.m.read32(sp + 4 * i).unwrap_or(0);
        if (0x0C01_0000..0x0C40_0000).contains(&(w & 0x1FFF_FFFF | 0x0C00_0000)) && w & 1 == 0 && (w >> 24 == 0x0C || w >> 24 == 0x8C) {
            returns.push(format!("{w:08x}"));
        }
    }
    println!("return addresses on the stack: {}", returns.join(" "));
    println!("code around PC:");
    let pc = dc.cpu.pc;
    show(&mut dc, pc.wrapping_sub(24), 24);
    for base in dumps {
        println!("from {base:#010x}:");
        show(&mut dc, base, 48);
    }
    // Where the CPU spends its time: a sample of the next 200,000 instructions.
    let mut hist = std::collections::BTreeMap::new();
    for _ in 0..200_000 {
        *hist.entry(dc.cpu.pc).or_insert(0u32) += 1;
        dc.run(1);
    }
    let mut top: Vec<_> = hist.into_iter().collect();
    top.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
    println!("hot addresses: {:x?}", &top[..top.len().min(12)]);
    for (pc, addr, size, value, cycle) in dc.m.vram_watch_log.drain(..) {
        println!("  watched write at {addr:#x} ({size} bytes, {value:#x}) by pc {pc:#010x} at cycle {cycle}");
    }
    println!("system registers touched ({}):", dc.m.touched.len());
    for (addr, a) in dc.m.touched.iter().take(1000) {
        println!("  {addr:#010x}  {:6} reads {:6} writes, last write {:#x}, first at {:#010x}", a.reads, a.writes, a.last_write, a.first_pc);
    }
    println!("registers nothing models ({}):", dc.m.unmodeled.len());
    for (addr, a) in dc.m.unmodeled.iter().take(1000) {
        println!("  {addr:#010x}  {:6} reads {:6} writes, last write {:#x}, first at {:#010x}", a.reads, a.writes, a.last_write, a.first_pc);
    }
}
