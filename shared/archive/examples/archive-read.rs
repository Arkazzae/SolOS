//! Takes the game of a console out of an archive and says what came out, how long it took and how
//! much memory it used: `archive-read SYS FILE [OUT]`. For checking real archives on the console.

use std::path::Path;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [sys, file, ..] = &args[..] else { panic!("usage: archive-read SYS FILE [OUT]") };
    let at = Instant::now();
    let rom = archive::read_game(Path::new(file), sys).unwrap();
    let took = at.elapsed();
    let peak = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let peak = peak.lines().find(|l| l.starts_with("VmHWM")).unwrap_or("VmHWM: ?").split_whitespace().nth(1).unwrap_or("?").to_owned();
    println!("{} bytes crc {:08x} in {:.2} s, peak {peak} kB", rom.len(), crc32fast::hash(&rom), took.as_secs_f64());
    if let Some(out) = args.get(2) {
        std::fs::write(out, rom).unwrap();
    }
}
