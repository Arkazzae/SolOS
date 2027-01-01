//! Measure Tekken 6 (ULUS-10466) inside the first round, including guest execution,
//! the GE, sound and LCD scanout. Pass the ISO and optionally the number of frames.
//! Uses a new temporary Memory Stick. No pacing, video driver or audio device.
use psp::buttons as b;
use psp::codecs::Codecs;
use psp::host::{
    console_crypto_host::ConsoleCryptoHost, dialogs::Dialogs, iso, storage_fs::GameFs,
};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Instant;

fn input(frame: u64) -> u32 {
    if (270..2820).contains(&frame) && frame % 90 < 12 {
        if frame < 1350 && (frame / 90).is_multiple_of(2) {
            b::START
        } else {
            b::CROSS
        }
    } else if frame >= 2820 && frame % 30 < 8 {
        b::RIGHT
            | if frame % 60 < 8 {
                b::SQUARE
            } else {
                b::TRIANGLE
            }
    } else {
        0
    }
}

fn main() {
    bench(None);
}

pub fn bench(renderer: Option<Box<dyn psp::ge::SceneRenderer>>) {
    let capture = std::env::var_os("BENCH_CAPTURE");
    // Compare every measured frame across builds made with the same Rust toolchain.
    // Avoid file I/O in the measured loop and leave tracing off for timing alone.
    let mut trace = std::env::var_os("BENCH_TRACE").map(|path| (path, String::new()));
    let path = std::env::args()
        .nth(1)
        .expect("bench-arcade GAME.iso [frames]");
    let frames: u64 = std::env::args().nth(2).map_or(300, |n| n.parse().unwrap());
    assert!(frames > 0);
    let root = std::env::temp_dir().join(format!("psp-arcade-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let stick = root.join("stick");
    std::fs::create_dir(&stick).unwrap();
    let program = iso::read_program(&mut std::fs::File::open(&path).unwrap()).unwrap();
    let mut psp = psp::Psp::boot_elf(&program.bytes).unwrap();
    psp.attach_filesystem(Box::new(GameFs::open(&path, &stick).unwrap()))
        .unwrap();
    let key = ConsoleCryptoHost::open(&stick, root.join("console-key")).unwrap();
    psp.attach_console_crypto(Box::new(key)).unwrap();
    psp.attach_atrac_decoder(Box::new(Codecs)).unwrap();
    psp.attach_mpeg_decoder(Box::new(Codecs)).unwrap();
    psp.attach_mp3_decoder(Box::new(Codecs)).unwrap();
    psp.set_pause_for_dialogs(false);
    if let Some(renderer) = renderer {
        psp.set_scene_renderer(renderer);
    }
    let mut dialogs = Dialogs::default();
    let mut last = Vec::new();
    let mut samples = Vec::new();
    let mut baseline = None;
    let mut states = std::collections::BTreeMap::new();
    let (mut changed, mut audible, mut bars) = (0, 0, 0);
    let start = 2820;
    let mut deadline = 0.0;
    for frame in 1..=start + frames {
        if frame == start + 1 {
            let k = psp.kernel().unwrap();
            states.clone_from(&k.ge.state_stats);
            baseline = Some((k.ge.stats(), psp.instructions(), Instant::now()));
        }
        let tick = Instant::now();
        let held = input(frame);
        psp.set_input(held, 128, 128);
        dialogs.update(&mut psp, held).unwrap();
        deadline += 1_001_000.0 / 60.0;
        let result = psp.run_until(deadline as u64, 20_000_000).unwrap();
        assert_eq!(result.reason, psp::StopReason::BudgetExhausted);
        let audio = psp.drain_audio(48_000);
        let lcd = psp.frame().unwrap();
        if frame <= start {
            if frame % 600 == 0 {
                eprintln!("warming up {frame}");
            }
            continue;
        }
        let mut lcd = lcd.unwrap();
        dialogs.composite(&mut lcd);
        audible += u64::from(audio.iter().any(|&v| v != [0, 0]));
        changed += u64::from(last != lcd.rgba);
        bars += u64::from(
            lcd.rgba[12 * 480 * 4..30 * 480 * 4]
                .chunks_exact(480 * 4)
                .any(|row| {
                    row.chunks_exact(4)
                        .filter(|p| p[0] < 48 && p[1] > 144 && p[2] > 72)
                        .count()
                        > 150
                }),
        );
        if let Some(dir) = &capture
            && (frame - start) % 45 == 1
        {
            let path = std::path::Path::new(dir).join(format!("{frame}.ppm"));
            let mut ppm = b"P6\n480 272\n255\n".to_vec();
            for p in lcd.rgba.chunks_exact(4) {
                ppm.extend_from_slice(&p[..3]);
            }
            std::fs::write(path, ppm).unwrap();
        }
        if let Some((_, rows)) = &mut trace {
            use std::fmt::Write;
            let mut picture = DefaultHasher::new();
            let mut sound = DefaultHasher::new();
            lcd.rgba.hash(&mut picture);
            audio.hash(&mut sound);
            writeln!(
                rows,
                "{frame}\t{}\t{:08x}\t{:016x}\t{:016x}",
                psp.instructions(),
                psp.cpu().pc,
                picture.finish(),
                sound.finish(),
            )
            .unwrap();
        }
        last = lcd.rgba;
        samples.push(tick.elapsed().as_secs_f64() * 1000.0);
    }
    let (old, instructions, then) = baseline.unwrap();
    let secs = then.elapsed().as_secs_f64();
    if let Some((path, rows)) = trace {
        std::fs::write(path, rows).unwrap();
    }
    let ge = &psp.kernel().unwrap().ge;
    let new = ge.stats();
    let count = frames as f64;
    let time = (new.run_nanos - old.run_nanos) as f64 / count / 1e6;
    samples.sort_by(f64::total_cmp);
    println!(
        "frames={frames} changed={changed} audible={audible} health_bars={bars} seconds={secs:.3} fps={:.2} different_per_second={:.2}",
        count / secs,
        changed as f64 / secs
    );
    println!(
        "ms/frame={:.3} ge_ms={time:.3} other_ms={:.3} p50={:.3} p95={:.3} instructions={} draws={} primitives={} pixels={} banded={}",
        secs * 1000. / count,
        secs * 1000. / count - time,
        samples[samples.len() / 2],
        samples[samples.len() * 95 / 100],
        (psp.instructions() - instructions) / frames,
        (new.draw_calls - old.draw_calls) / frames,
        (new.primitives - old.primitives) / frames,
        (new.pixels - old.pixels) / frames,
        (new.banded_draws - old.banded_draws) / frames
    );
    let mut by_time: Vec<_> = ge
        .state_stats
        .iter()
        .map(|(key, &(d, p, t))| {
            let (od, op, ot) = states.get(key).copied().unwrap_or_default();
            (t - ot, d - od, p - op, key)
        })
        .collect();
    by_time.sort_unstable_by(|a, b| b.cmp(a));
    for (t, d, p, key) in by_time.iter().take(24) {
        println!(
            "{:6.3} ms {:5.1} draws {:6} px {key}",
            *t as f64 / count / 1e6,
            *d as f64 / count,
            p / frames
        );
    }
    drop(psp);
    std::fs::remove_dir_all(root).unwrap();
    assert!(
        bars * 2 > frames && audible > 0 && changed > 0,
        "missing battle, sound or motion"
    );
}
