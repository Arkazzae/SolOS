//! Headless HuCard and CD data track runner with video, sound, pads and states.
use std::{fs, io::Write, path::PathBuf};

use pce::{PLAYERS, Pce, Region};

const USAGE: &str = "usage: run-pce ROM FRAMES OUT.ppm [EVERY] [--region japan|usa] \
[--press [PLAYER:]BUTTON@FRAME[:DURATION]] [--wav OUT.wav] [--load-state STATE] [--save-state STATE] \
[--warmup FRAMES] [--ram HEXADDRESS:LENGTH] [--vram OUT] [--hash]\nbuttons: up down left right 1 2 select run";

struct Press {
    port: usize,
    button: u16,
    first: u32,
    end: u32,
}

fn press(value: &str) -> Result<Press, Box<dyn std::error::Error>> {
    let (name, at) = value.split_once('@').ok_or("expected BUTTON@FRAME[:DURATION]")?;
    let (port, name) = match name.split_once(':') {
        Some((player, name)) => (player.parse::<usize>()?.checked_sub(1).ok_or("players count from 1")?, name),
        None => (0, name),
    };
    if port >= PLAYERS {
        return Err("no such player".into());
    }
    let button = match name.to_ascii_lowercase().as_str() {
        "up" => pce::UP,
        "down" => pce::DOWN,
        "left" => pce::LEFT,
        "right" => pce::RIGHT,
        "1" | "i" => pce::I,
        "2" | "ii" => pce::II,
        "select" => pce::SELECT,
        "run" | "start" => pce::RUN,
        _ => return Err("unknown button".into()),
    };
    let (first, duration) = at.split_once(':').unwrap_or((at, "6"));
    let first: u32 = first.parse()?;
    let duration: u32 = duration.parse()?;
    Ok(Press { port, button, first, end: first + duration })
}

fn ppm(path: &std::path::Path, pce: &Pce) -> std::io::Result<()> {
    let (w, h) = pce.dimensions();
    let mut bytes = format!("P6\n{w} {h}\n255\n").into_bytes();
    for &p in pce.frame() {
        let (r, g, b) = ((p >> 11) as u8, ((p >> 5) & 63) as u8, (p & 31) as u8);
        bytes.extend_from_slice(&[(r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2)]);
    }
    fs::write(path, bytes)
}

fn fnv(data: impl Iterator<Item = u8>) -> u64 {
    data.fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut positional = Vec::new();
    let (mut wav, mut load_state, mut save_state, mut region) = (None, None, None, None);
    let (mut presses, mut warmup, mut ram, mut hash, mut vram) = (Vec::new(), 0u32, None, false, None);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or("missing option value");
        match arg.as_str() {
            "--wav" => wav = Some(PathBuf::from(value()?)),
            "--load-state" => load_state = Some(PathBuf::from(value()?)),
            "--save-state" => save_state = Some(PathBuf::from(value()?)),
            "--press" => presses.push(press(&value()?)?),
            "--warmup" => warmup = value()?.parse()?,
            "--hash" => hash = true,
            "--vram" => vram = Some(PathBuf::from(value()?)),
            "--ram" => {
                let v = value()?;
                let (at, len) = v.split_once(':').ok_or("expected HEXADDRESS:LENGTH")?;
                ram = Some((usize::from_str_radix(at.trim_start_matches("0x"), 16)?, len.parse::<usize>()?));
            }
            "--region" => {
                region = Some(match value()?.as_str() {
                    "japan" => Region::Japan,
                    "usa" => Region::Usa,
                    _ => return Err("region is japan or usa".into()),
                })
            }
            _ if arg.starts_with('-') => return Err(format!("unknown option {arg}\n{USAGE}").into()),
            _ => positional.push(arg),
        }
    }
    if !(3..=4).contains(&positional.len()) {
        return Err(USAGE.into());
    }
    let frames: u32 = positional[1].parse()?;
    let every = positional.get(3).map(|s| s.parse::<u32>()).transpose()?;
    if frames == 0 || every == Some(0) || warmup >= frames {
        return Err("invalid frame count or warmup".into());
    }
    let picture = PathBuf::from(&positional[2]);
    let rom = fs::read(&positional[0])?;
    let ext = std::path::Path::new(&positional[0]).extension().unwrap_or_default().to_ascii_lowercase();
    let mut pce = match (ext.to_str(), region) {
        (Some("sgx" | "pcecd" | "iso"), Some(Region::Usa)) => return Err("SuperGrafx and CD only support Japan".into()),
        (Some("sgx"), _) => Pce::new_sgx(&rom)?,
        (Some("pcecd" | "iso"), _) => Pce::new_cd(&rom)?,
        (_, Some(region)) => Pce::with_region(&rom, region)?,
        (_, None) => Pce::new(&rom)?,
    };
    if let Some(path) = load_state {
        pce.load_state(&fs::read(path)?)?;
    }
    eprintln!("{:?}", pce.region());
    let mut started = std::time::Instant::now();
    let mut audio = Vec::new();
    for frame in 1..=frames {
        if frame == warmup + 1 {
            started = std::time::Instant::now();
        }
        let mut pads = [0; PLAYERS];
        for p in &presses {
            if (p.first..p.end).contains(&frame) {
                pads[p.port] |= p.button;
            }
        }
        pce.run_frame(pads);
        if wav.is_some() {
            audio.extend_from_slice(pce.audio());
        }
        if every.is_some_and(|n| frame % n == 0) {
            let stem = picture.file_stem().ok_or("missing picture filename")?.to_string_lossy();
            ppm(&picture.with_file_name(format!("{stem}-{frame:06}.ppm")), &pce)?;
        }
    }
    let seconds = started.elapsed().as_secs_f64();
    eprintln!("{:.1} fps; {}", f64::from(frames - warmup) / seconds, pce.debug());
    if hash {
        println!("{:016x}", fnv(pce.frame().iter().flat_map(|p| p.to_le_bytes())));
    }
    ppm(&picture, &pce)?;
    if let Some((at, len)) = ram {
        for row in (0..len).step_by(16) {
            let bytes: Vec<String> =
                (row..len.min(row + 16)).map(|i| format!("{:02x}", pce.ram()[(at + i) % pce.ram().len()])).collect();
            eprintln!("{:04x}: {}", at + row, bytes.join(" "));
        }
    }
    if let Some(path) = vram {
        fs::write(path, pce.vram().iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>())?;
    }
    if let Some(path) = save_state {
        fs::write(path, pce.save_state())?;
    }
    if let Some(path) = wav {
        let size = u32::try_from(audio.len() * 2)?;
        let mut file = fs::File::create(path)?;
        file.write_all(b"RIFF")?;
        file.write_all(&(size + 36).to_le_bytes())?;
        file.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x02\0")?;
        file.write_all(&pce::SAMPLE_HZ.to_le_bytes())?;
        file.write_all(&(pce::SAMPLE_HZ * 4).to_le_bytes())?;
        file.write_all(b"\x04\0\x10\0data")?;
        file.write_all(&size.to_le_bytes())?;
        for sample in audio {
            file.write_all(&sample.to_le_bytes())?;
        }
    }
    Ok(())
}
