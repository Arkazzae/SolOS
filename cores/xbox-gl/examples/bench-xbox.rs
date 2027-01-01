//! Time a whole Xbox scene including XID input, scanout and the audio mix.
//! One sample ends at the next refresh, even if the game never flipped.
//! The run does not sleep, present to a monitor or send sound to a device.

use std::collections::hash_map::DefaultHasher;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{BufWriter, Read, Write};
use std::time::{Duration, Instant};
use xbox::machine::Machine;
use xbox::ohci::Pad;

#[path = "../../xbox/examples/support/pad.rs"]
mod pad;

const USAGE: &str = "bench-xbox IMAGE REFRESHES [--load STATE] [--save STATE] [--trace TSV]
    [--pad-at OFFSET STATE]... [--jit] [--gpu]
Offsets start at zero for this run, including after a load. Use the run-xbox pad syntax.";

struct Options {
    image: String,
    count: usize,
    load: Option<String>,
    save: Option<String>,
    trace: Option<String>,
    pad: Vec<(usize, Pad)>,
    jit: bool,
    gpu: bool,
}

fn options(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let image = args.next().ok_or(USAGE)?;
    let count = args
        .next()
        .ok_or(USAGE)?
        .parse()
        .ok()
        .filter(|n| (1..=36_000).contains(n))
        .ok_or("expected 1 to 36000 refreshes")?;
    let mut opt = Options {
        image,
        count,
        load: None,
        save: None,
        trace: None,
        pad: Vec::new(),
        jit: false,
        gpu: false,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--jit" => opt.jit = true,
            "--gpu" => opt.gpu = true,
            "--load" => opt.load = Some(args.next().ok_or(USAGE)?),
            "--save" => opt.save = Some(args.next().ok_or(USAGE)?),
            "--trace" => opt.trace = Some(args.next().ok_or(USAGE)?),
            "--pad-at" => {
                let i = args
                    .next()
                    .ok_or(USAGE)?
                    .parse()
                    .ok()
                    .filter(|&n| n < count)
                    .ok_or("pad offset outside run")?;
                let state = pad::pad_state(&args.next().ok_or(USAGE)?)?;
                opt.pad.push((i, state));
            }
            _ => return Err(format!("unknown argument {arg}\n{USAGE}")),
        }
    }
    opt.pad.sort_by_key(|&(i, _)| i);
    Ok(opt)
}

fn digest<T: Hash>(value: &T) -> u64 {
    let mut hash = DefaultHasher::new();
    value.hash(&mut hash);
    hash.finish()
}

fn percentile(sorted: &[Duration], percent: usize) -> f64 {
    sorted[(sorted.len() * percent).div_ceil(100) - 1].as_secs_f64() * 1000.0
}

fn pad_reports(machine: &Machine) -> u64 {
    machine.memory.ohci().map_or(0, |usb| usb.pad_reports())
}

fn refresh(machine: &mut Machine) -> Result<(), String> {
    let before = machine.refreshes;
    machine.run_until_refresh(100_000_000).map_err(|why| {
        format!(
            "Xbox stopped at {:#010x}, refresh {}: {why}",
            machine.kernel.cpu.eip, machine.refreshes
        )
    })?;
    if machine.refreshes == before {
        return Err(format!(
            "no refresh within 100 million steps at {:#010x}",
            machine.kernel.cpu.eip
        ));
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if matches!(std::env::args().nth(1).as_deref(), Some("--help" | "-h")) {
        println!("{USAGE}");
        return Ok(());
    }
    let opt = options(std::env::args().skip(1))?;
    let mut machine = xbox::image::open(File::open(&opt.image)?)?;
    if opt.jit && !machine.set_jit(true) {
        return Err("Xbox AArch64 recompiler unavailable".into());
    }
    if opt.gpu {
        let renderer = xbox_gl::Renderer::new()?;
        println!("renderer={}", renderer.name());
        machine.set_renderer(Box::new(renderer));
    }
    if let Some(path) = opt.load {
        let mut bytes = Vec::new();
        // Include one byte beyond the snapshot limit so an oversized input
        // cannot be accepted by silently truncating its tail.
        File::open(path)?.take((256 << 20) + 1).read_to_end(&mut bytes)?;
        machine.load_state(&bytes)?;
    }
    let mut trace = opt.trace.map(File::create_new).transpose()?.map(BufWriter::new);
    if let Some(out) = &mut trace {
        writeln!(
            out,
            "refresh\tsteps\tflips\tpad_reports\tpicture\taudio\tsamples\telapsed_us"
        )?;
    }
    let mut changes = opt.pad.into_iter().peekable();
    let mut pad = Pad::default();
    let (mut previous, mut picture, mut sound) = (Vec::new(), Vec::new(), Vec::new());
    let mut times = Vec::with_capacity(opt.count);
    let (mut changed, mut audible, mut empty, mut samples, mut late) = (0, 0, 0, 0usize, 0);
    let (first, steps, flips, draws, reports) = (
        machine.refreshes,
        machine.steps,
        machine.gpu_flips,
        machine.gpu_draws,
        pad_reports(&machine),
    );
    for i in 0..opt.count {
        while let Some((_, state)) = changes.next_if(|&(at, _)| at == i) {
            pad = state;
        }
        let start = Instant::now();
        machine.memory.set_pad(Some(pad));
        refresh(&mut machine)?;
        machine.drain_audio(&mut sound);
        if machine.scanout(&mut picture)?.is_none() {
            picture.clear();
        }
        let elapsed = start.elapsed();
        times.push(elapsed);
        late += i32::from(elapsed.as_secs_f64() > 1.0 / 60.0);
        changed += i32::from(i != 0 && picture != previous);
        audible += i32::from(sound.iter().any(|&s| s != 0));
        empty += i32::from(sound.is_empty());
        samples += sound.len() / 2;
        if let Some(out) = &mut trace {
            writeln!(
                out,
                "{}\t{}\t{}\t{}\t{:016x}\t{:016x}\t{}\t{}",
                machine.refreshes,
                machine.steps,
                machine.gpu_flips,
                pad_reports(&machine),
                digest(&picture),
                digest(&sound),
                sound.len() / 2,
                elapsed.as_micros()
            )?;
        }
        std::mem::swap(&mut previous, &mut picture);
    }
    if let Some(mut out) = trace {
        out.flush()?;
    }
    let seconds = times.iter().sum::<Duration>().as_secs_f64();
    let refreshes = machine.refreshes - first;
    let rate = refreshes as f64 / seconds;
    times.sort_unstable();
    println!(
        "start={first} end={} seconds={seconds:.4} refresh_hz={rate:.3} speed={:.4}x steps={} flips={} draws={} reports={}",
        machine.refreshes,
        rate / 60.0,
        machine.steps - steps,
        machine.gpu_flips - flips,
        machine.gpu_draws - draws,
        pad_reports(&machine).saturating_sub(reports)
    );
    println!(
        "samples={} changed={changed} audible={audible} empty={empty} stereo_pairs={samples} late={late} p50_ms={:.3} p95_ms={:.3} p99_ms={:.3}",
        times.len(),
        percentile(&times, 50),
        percentile(&times, 95),
        percentile(&times, 99)
    );
    if opt.jit {
        println!("jit={:?}", machine.jit_stats());
    }
    if opt.gpu {
        println!("gpu={:?}", machine.renderer_stats());
    }
    if let Some(path) = opt.save {
        let bytes = machine.save_state();
        if bytes.is_empty() {
            return Err("cannot save Xbox state".into());
        }
        File::create_new(path)?.write_all(&bytes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_schedule_is_relative_to_the_loaded_state() {
        let opts = |args: &str| options(args.split_whitespace().map(str::to_owned));
        let opt = opts("a 60 --load b --pad-at 15 0 --pad-at 0 start").unwrap();
        assert_eq!(opt.pad[0].0, 0);
        assert_eq!(opt.pad[0].1.buttons, 16);
        assert_eq!(opt.pad[1], (15, Pad::default()));
        for invalid in [
            "a 0",
            "a 36001",
            "a 12 --pad-at 12 a",
            "a 12 --pad-at 0 x=300",
            "a 12 --trace",
        ] {
            assert!(opts(invalid).is_err());
        }
    }

    #[test]
    fn nearest_rank_includes_the_worst_refresh_in_short_runs() {
        let times = [1, 2, 3, 5].map(Duration::from_millis);
        assert_eq!(percentile(&times, 50), 2.0);
        assert_eq!(percentile(&times, 99), 5.0);
    }
}
