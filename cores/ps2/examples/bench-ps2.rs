//! Measure uncapped field throughput including GS scanout and SPU2 mixing.
//! Set PS2_BENCH_PC to the first field to profile. Sampling adds overhead,
//! so leave it unset when comparing throughput.
//! cargo run -p ps2 --release --features chd --example bench-ps2 -- game.iso 240
use ps2::{Ps2, StopReason, cdvd_hle, video_timing::EE_CLOCK_HZ};
use std::{collections::HashMap, env, error::Error, path::Path, time::Instant};

/// Attribute a machine.run slice to the EE code at its start. Wall time
/// includes overlapping VU, IOP and GS work. A busy wait can dominate the
/// emulated clocks while using very little host time.
#[derive(Default)]
struct Profile {
    blocks: HashMap<u32, (u64, u128)>,
    ticks: u64,
    nanos: u128,
}

impl Profile {
    fn record(&mut self, pc: u32, ticks: u64, nanos: u128) {
        let block = self.blocks.entry(pc & !63).or_default();
        block.0 += ticks;
        block.1 += nanos;
        self.ticks += ticks;
        self.nanos += nanos;
    }

    fn report(self, machine: &Ps2) {
        let mut blocks: Vec<_> = self.blocks.into_iter().collect();
        blocks.sort_unstable_by_key(|(_, (_, ns))| std::cmp::Reverse(*ns));
        eprintln!("EE PC block   host %    clocks %   final RAM words");
        for (pc, (ticks, nanos)) in blocks.into_iter().take(12) {
            let time = 100.0 * nanos as f64 / self.nanos.max(1) as f64;
            let clocks = 100.0 * ticks as f64 / self.ticks.max(1) as f64;
            eprint!("{pc:08x}  {time:8.2}  {clocks:10.2}  ");
            for index in 0..16 {
                if let Ok(word) = machine.memory().read_u32(pc + index * 4) {
                    eprint!(" {word:08x}");
                }
            }
            eprintln!();
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let path = args.next().ok_or("usage: bench-ps2 GAME [fields]")?;
    let fields = args
        .next()
        .map_or(Ok(180), |n| n.to_string_lossy().parse::<u64>())?;
    if fields == 0 || args.next().is_some() {
        return Err("usage: bench-ps2 GAME [positive field count]".into());
    }
    let profile_from = env::var("PS2_BENCH_PC")
        .ok()
        .map(|s| s.parse::<u64>())
        .transpose()?;
    let path = Path::new(&path);
    let (program, mut disc) = ps2::host::read_input(path, true)?;
    let mut profile = cdvd_hle::DriveProfile::default();
    let boot = if let Some(reader) = &mut disc {
        profile.disc_type = Some(cdvd_hle::infer_disc_type(reader.as_mut())?);
        profile.rtc = Some(cdvd_hle::rtc_from_unix(123456789));
        format!("cdrom0:\\{}", program.source.replace('/', "\\"))
    } else {
        format!(
            "host:{}",
            path.file_name().unwrap_or_default().to_string_lossy()
        )
    };
    let mut machine = Ps2::boot_elf_with_drive_profile(&program.bytes, boot.as_bytes(), profile)?;
    if let Some(disc) = disc {
        machine.attach_disc(disc)?;
    }
    machine.connect_memcard(0);
    let mut profile = Profile::default();
    let mut last = None;
    let (mut changed, mut displayed, mut audio, mut clocks) = (0, 0, 0, 0u64);
    let (mut base, mut start_clocks) = (0, 0);
    let start = Instant::now();
    let mut then = start;
    println!("fields\tseconds\tfields/s\tspeed\tscanouts\tchanges\tstereo samples");
    for field in 1..=fields {
        let sampling = profile_from.is_some_and(|first| field >= first);
        let until = clocks + EE_CLOCK_HZ;
        loop {
            let ticks = machine
                .video_timing()
                .next_event_clocks()
                .unwrap_or(4096)
                .min(4096);
            let sample = sampling.then(|| (machine.cpu().pc, Instant::now()));
            let result = machine.run(ticks)?;
            if let Some((pc, began)) = sample {
                profile.record(pc, ticks, began.elapsed().as_nanos());
            }
            if result.reason != StopReason::BudgetExhausted {
                return Err(
                    format!("stopped at {:#x}: {:?}", machine.cpu().pc, result.reason).into(),
                );
            }
            clocks += ticks;
            if machine.video_timing().fields() == field {
                break;
            }
            if clocks >= until {
                return Err("no vertical edge in one emulated second".into());
            }
        }
        audio += machine.drain_audio().len();
        if let Ok(frame) = machine.frame() {
            displayed += 1;
            let image = (frame.width, frame.height, frame.pixels);
            if last.as_ref() != Some(&image) {
                changed += 1;
                last = Some(image);
            }
        }
        if field % 60 == 0 || field == fields {
            let elapsed = then.elapsed().as_secs_f64();
            let rate = (field - base) as f64 / elapsed;
            let speed = (clocks - start_clocks) as f64 / EE_CLOCK_HZ as f64 / elapsed;
            println!(
                "{}-{field}\t{elapsed:.3}\t{rate:.2}\t{speed:.3}x\t{displayed}\t{changed}\t{audio}",
                base + 1
            );
            (base, start_clocks, displayed, changed, audio) = (field, clocks, 0, 0, 0);
            then = Instant::now();
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "total {fields} fields in {elapsed:.3}s, {:.2} fields/s, {:.3}x real time",
        fields as f64 / elapsed,
        clocks as f64 / EE_CLOCK_HZ as f64 / elapsed
    );
    if profile.ticks > 0 {
        profile.report(&machine);
    }
    Ok(())
}
