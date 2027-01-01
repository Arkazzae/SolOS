//! A headless GameCube runner drawing through OpenGL ES 3.1 on a board's GPU (no display):
//! run-gl [--load-state FILE] [--card FILE] [--frame PPM] [--frame-every FIELDS] [--jit] [--software] [--same-thread] [--sync-copies]
//!        [--reload-at INSTRUCTIONS] DISC BUDGET

use disc::gamecube::Disc;
use gamecube::GameCube;
use gamecube_gl::GlRenderer;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

fn write_frame(machine: &GameCube, path: &Path) -> bool {
    let Ok(Some(frame)) = machine.frame_rgb() else { return false };
    let mut out = Vec::with_capacity(frame.pixels.len() * 3 + 32);
    write!(out, "P6\n{} {}\n255\n", frame.width, frame.height).unwrap();
    for pixel in &frame.pixels {
        out.extend_from_slice(&[(pixel >> 16) as u8, (pixel >> 8) as u8, *pixel as u8]);
    }
    std::fs::write(path, out).unwrap();
    true
}

fn main() {
    let mut args = std::env::args().skip(1).peekable();
    let (mut state, mut card_path, mut frame, mut every, mut jit, mut software, mut profile, mut same_thread, mut syncs, mut reload) =
        (None, None, None, 0u64, false, false, false, false, false, None::<u64>);
    let mut rest = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--load-state" => state = args.next(),
            "--card" => card_path = args.next(),
            "--frame" => frame = args.next(),
            "--frame-every" => every = args.next().unwrap().parse().unwrap(),
            "--jit" => jit = true,
            "--software" => software = true,
            "--profile" => profile = true,
            "--same-thread" => same_thread = true,
            "--sync-copies" => syncs = true,
            "--reload-at" => reload = args.next().map(|n| n.parse().unwrap()),
            _ => rest.push(arg),
        }
    }
    let [disc, budget] = rest.as_slice() else { panic!("usage: run-gl [options] DISC BUDGET") };
    let budget: u64 = budget.parse().unwrap();
    let mut disc = Disc::open(Path::new(disc)).expect("disc");
    let mut machine = GameCube::boot_disc(&mut |offset, out| disc.read_at(offset, out).map_err(|_| ())).expect("boot");
    if let Some(path) = &card_path {
        let data = std::fs::read(path).unwrap_or_else(|_| gamecube::card::format(gamecube::card::MBIT_251, 0));
        machine.set_memory_card(0, Some(data)).unwrap();
    }
    if let Some(path) = state {
        machine.load_state(&std::fs::read(path).unwrap()).expect("state");
    }
    machine.jit.enabled = jit;
    machine.memory_mut().devices.gx.set_fill_threads(4);
    let counters = !software;
    if !software && same_thread {
        machine.memory_mut().devices.gx.set_renderer(Some(Box::new(GlRenderer::headless().expect("renderer"))));
    } else if !software {
        let made = machine.memory_mut().devices.gx.set_renderer_thread(Box::new(|| {
            let renderer = GlRenderer::headless().expect("renderer");
            Some(Box::new(renderer) as Box<dyn gamecube::gx::Renderer>)
        }));
        assert!(made, "the GX thread's renderer");
        machine.memory_mut().devices.gx.set_thread_syncs(syncs);
    }
    // Where the machine's thread is, sampled every 100 us (as run-gamecube --profile).
    let sampling = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(profile));
    let sampler = profile.then(|| {
        let sampling = sampling.clone();
        std::thread::spawn(move || {
            let mut counts = [0u64; gamecube::phase::NAMES.len()];
            while sampling.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_micros(100));
                counts[usize::from(gamecube::phase::PHASE.load(std::sync::atomic::Ordering::Relaxed))] += 1;
            }
            counts
        })
    });
    let first_field = machine.memory().devices.fields;
    let start = Instant::now();
    let mut executed = 0;
    let mut last_written = u64::MAX;
    while executed < budget {
        let (ran, result) = machine.run_slice(budget - executed);
        executed += ran;
        result.expect("cpu");
        // A saved state taken and loaded while a game runs, as Quick Resume does.
        if reload.is_some_and(|at| executed >= at) {
            reload = None;
            let saved = machine.save_state();
            machine.load_state(&saved).expect("state");
        }
        if let Some(request) = machine.memory_mut().devices.take_disc_request() {
            let mut data = vec![0; request.length];
            let read = disc.read_at(request.offset, &mut data);
            machine.memory_mut().complete_disc_read(&request, read.map(|()| data.as_slice()).map_err(|_| ())).expect("disc read");
        }
        if let Some((offset, length)) = machine.memory_mut().devices.take_stream_request() {
            let mut data = vec![0; length];
            let read = disc.read_at(offset, &mut data).is_ok();
            machine.memory_mut().devices.complete_stream_read(offset, if read { &data } else { &[] });
        }
        let fields = machine.memory().devices.fields;
        if every != 0 && fields % every == 0 && fields != last_written {
            if let Some(path) = &frame {
                write_frame(&machine, Path::new(&format!("{path}-{fields:05}.ppm")));
            }
            last_written = fields;
        }
    }
    machine.memory().devices.gx.wait_for_ram();
    let seconds = start.elapsed().as_secs_f64();
    let fields = machine.memory().devices.fields - first_field;
    if let Some(path) = &frame {
        write_frame(&machine, Path::new(path));
    }
    if let Some(sampler) = sampler {
        sampling.store(false, std::sync::atomic::Ordering::Relaxed);
        let counts = sampler.join().unwrap_or_default();
        let total = counts.iter().sum::<u64>().max(1);
        let shares: Vec<String> = counts.iter().zip(gamecube::phase::NAMES).filter(|(count, _)| **count != 0).map(|(&count, name)| format!("{name} {:.1}%", 100.0 * count as f64 / total as f64)).collect();
        println!("profile {}", shares.join(", "));
    }
    println!("instructions={executed}");
    println!("host.seconds={seconds:.3}");
    println!("video.fields={}", machine.memory().devices.fields);
    println!("video.fields_run={fields}");
    println!("video.fields_per_second={:.2}", fields as f64 / seconds);
    if jit {
        println!("jit.stats={:?}", machine.jit.stats);
    }
    println!("gx.stats={:?}", machine.memory().devices.gx.stats);
    println!("gpu={counters}");
    if let Some((busy, waited)) = machine.memory().devices.gx.thread_seconds() {
        println!("gx.thread busy {busy:.3} s, the machine waited {waited:.3} s");
    }
    machine.memory_mut().devices.gx.set_renderer(None);
}
