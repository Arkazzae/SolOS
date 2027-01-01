//! Replays a GPU capture (`run-xbox --gpu-capture PREFIX`) through a fresh PGRAPH over the
//! captured RAM and instance memory: `replay-xbox PREFIX [--frame OUT.ppm]`. Replay is where the
//! rendering is worked on, in seconds instead of the minutes the start-up takes.
//! Use `replay-xbox PREFIX --render --timing` to time the method loop on stderr.
//! Capture loading is excluded. Optional frame export takes place inside the loop.

#[path = "support/sampler.rs"]
mod sampler;

use xbox::capture;
use xbox::pgraph::{Effect, Pgraph};

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let prefix = args.next().ok_or("usage: replay-xbox PREFIX [--dump-draw N] [--render] [--timing] [--frame-after-flip N OUT.ppm]")?;
    // Print the Kelvin state as it is after the Nth draw (counting from 1) and stop there.
    let mut dump_draw = None;
    // Draw for real, and write the color surface as a PPM after the Nth flip (1-based).
    let mut render = false;
    let mut timing = false;
    let mut frame: Option<(u64, String)> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dump-draw" => {
                dump_draw = Some(args.next().ok_or("--dump-draw requires a draw number")?.parse::<u64>().map_err(|e| e.to_string())?)
            }
            "--render" => render = true,
            "--timing" => timing = true,
            "--frame-after-flip" => {
                let n = args.next().ok_or("--frame-after-flip requires N and a path")?.parse::<u64>().map_err(|e| e.to_string())?;
                frame = Some((n, args.next().ok_or("--frame-after-flip requires N and a path")?));
            }
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    let read = |extension: &str| {
        let path = format!("{prefix}{extension}");
        std::fs::read(&path).map_err(|e| format!("{path}: {e}"))
    };
    sampler::start();
    let methods = capture::decode_methods(&read(".methods")?)?;
    let mut memory = capture::restore(&read(".ram")?, &read(".pramin")?).map_err(|e| e.to_string())?;
    let mut graph = Pgraph::new();
    graph.set_survey(true);
    graph.set_render(render);
    let (mut draws, mut vertices, mut pixels, mut clears, mut flips) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut stopped = None;
    let started = timing.then(std::time::Instant::now);
    let report_timing = || {
        if let Some(started) = started {
            eprintln!("replay_ms={:.3}", started.elapsed().as_secs_f64() * 1000.0);
        }
    };
    for (index, method) in methods.iter().enumerate() {
        match graph.execute(method, &mut memory) {
            Ok(Effect::Draw { vertices: count, pixels: written, .. }) => {
                draws += 1;
                vertices += count;
                pixels += written;
                if dump_draw == Some(draws) {
                    report_timing();
                    let dump = graph.kelvin_dump().ok_or("no Kelvin object")?;
                    for (method, value) in &dump.latch {
                        println!("latch {method:04x} {value:08x}");
                    }
                    for (slot, words) in dump.program.iter().enumerate() {
                        if words.iter().any(|&w| w != 0) {
                            println!("program {slot:3} {:08x} {:08x} {:08x} {:08x}", words[0], words[1], words[2], words[3]);
                        }
                    }
                    for (index, words) in dump.constants.iter().enumerate() {
                        if words.iter().any(|&w| w != 0) {
                            println!(
                                "constant {index:3} {:08x} {:08x} {:08x} {:08x}  ({} {} {} {})",
                                words[0], words[1], words[2], words[3],
                                f32::from_bits(words[0]), f32::from_bits(words[1]), f32::from_bits(words[2]), f32::from_bits(words[3])
                            );
                        }
                    }
                    println!("inline {}", dump.inline_words.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" "));
                    return Ok(());
                }
            }
            Ok(Effect::Clear { .. }) => clears += 1,
            Ok(Effect::Flipped { .. }) => {
                flips += 1;
                if let Some((n, path)) = &frame
                    && *n == flips
                {
                    let (width, height, rgb) = graph.read_color_surface(&memory).map_err(|e| e.to_string())?;
                    let mut file = format!("P6\n{width} {height}\n255\n").into_bytes();
                    file.extend_from_slice(&rgb);
                    std::fs::write(path, file).map_err(|e| format!("{path}: {e}"))?;
                }
            }
            // The flip stall waits for the display to catch up, which a replay has no display for.
            Ok(_) => {}
            Err(error) => {
                stopped = Some(format!("method {index} ({:#06x}): {error}", method.method));
                break;
            }
        }
    }
    report_timing();
    sampler::finish();
    println!(
        "{{\"methods\":{},\"draws\":{draws},\"draw_vertices\":{vertices},\"draw_pixels\":{pixels},\"clears\":{clears},\"flips\":{flips},\"stopped\":{}}}",
        methods.len(),
        stopped.map_or("null".to_string(), |text| format!("{text:?}")),
    );
    Ok(())
}
