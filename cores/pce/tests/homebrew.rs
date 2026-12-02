//! The free programs that come with HuC, run headless. They are not in the repository: unpack the examples' .pce files
//! into `$SOL_PCE_TESTS/homebrew/` (each named after its path, with / as _). Without them these tests print a note and
//! pass, so `cargo test -p pce` works everywhere.

use pce::{PLAYERS, Pce};
use std::path::PathBuf;

fn directory() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("SOL_PCE_TESTS")?).join("homebrew");
    dir.is_dir().then_some(dir)
}

fn rom(name: &str) -> Option<Vec<u8>> {
    let Some(dir) = directory() else {
        println!("SOL_PCE_TESTS is not set: skipped");
        return None;
    };
    Some(std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}")))
}

fn hash(frame: &[u16]) -> u64 {
    frame.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &p| (h ^ u64::from(p)).wrapping_mul(0x100_0000_01b3))
}

/// The text a program has put on a 32-wide tile map, whose font is at tile $80 + ASCII.
fn screen_text(pce: &Pce) -> Vec<String> {
    pce.vram()[..32 * 32]
        .chunks(32)
        .map(|row| {
            row.iter().map(|&word| char::from(((word & 0xfff).wrapping_sub(0x80) as u8).clamp(32, 126))).collect()
        })
        .collect()
}

/// The number after the `=` on the line that has this label.
fn figure(text: &[String], label: &str) -> i32 {
    let line = text.iter().find(|line| line.contains(label)).unwrap_or_else(|| panic!("no line {label}: {text:#?}"));
    let digits: String = line.rsplit('=').next().unwrap().chars().filter(char::is_ascii_digit).collect();
    digits.parse().unwrap_or_else(|_| panic!("{line}"))
}

/// Elmer's dmatest measures, with the VDC's interrupts and the processor's own cycle count, how long after a raster
/// interrupt on line 220 the vertical blank comes and each DMA ends. The figures in his notes are a real console's.
#[test]
fn dma_and_vertical_blank_timing_are_the_consoles() {
    let Some(rom) = rom("asm_elmer_rom-bare-dmatest_dmatest.pce") else { return };
    let mut pce = Pce::new(&rom).unwrap();
    for _ in 0..300 {
        pce.run_frame([0; PLAYERS]);
    }
    let text = screen_text(&pce);
    for (label, console) in [
        ("VBLANK", 1010),
        ("SATB-DMA end", 2398),
        ("128 word VRAM-DMA end", 1702),
        ("256 word VRAM-DMA end", 2396),
        ("512 word VRAM-DMA end", 3782),
        ("SATB and 256 word VRAM", 3790),
    ] {
        let measured = figure(&text, label);
        assert!((measured - console).abs() <= 8, "{label}: {measured} here, {console} on the console");
    }
}

/// Elmer's rcrtest: from the interrupt on a line to the vertical blank that comes when the display ends.
#[test]
fn the_raster_interrupt_comes_when_it_should() {
    let Some(rom) = rom("asm_elmer_rom-bare-rcrtest_rcrtest.pce") else { return };
    let mut pce = Pce::new(&rom).unwrap();
    for _ in 0..300 {
        pce.run_frame([0; PLAYERS]);
    }
    let cycles: String = screen_text(&pce)
        .iter()
        .find(|line| line.contains("Cycles RCR to VBLANK"))
        .expect("the test's report")
        .rsplit(':')
        .next()
        .unwrap()
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    assert_eq!(cycles.parse::<i32>().unwrap(), 100);
}

#[test]
fn a_state_taken_in_a_game_replays_the_same_frames() {
    let Some(rom) = rom("huc_shmup_shmup.pce") else { return };
    let mut pce = Pce::new(&rom).unwrap();
    let pad = |frame: u32| if frame % 40 < 20 { [pce::RIGHT, 0, 0, 0, 0] } else { [pce::LEFT | pce::II, 0, 0, 0, 0] };
    for frame in 0..300 {
        pce.run_frame(pad(frame));
    }
    let state = pce.save_state();
    let mut first = Vec::new();
    for frame in 300..400 {
        pce.run_frame(pad(frame));
        first.push((hash(pce.frame()), pce.audio().to_vec()));
    }
    pce.load_state(&state).unwrap();
    for (n, frame) in (300..400).enumerate() {
        pce.run_frame(pad(frame));
        assert_eq!((hash(pce.frame()), pce.audio().to_vec()), first[n], "frame {frame}");
    }
}

/// Everything HuC builds for a plain PC Engine runs without taking the core down, and draws something.
#[test]
fn every_program_runs() {
    let Some(dir) = directory() else {
        println!("SOL_PCE_TESTS is not set: skipped");
        return;
    };
    let mut seen = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "pce") {
            continue;
        }
        let mut pce = Pce::new(&std::fs::read(&path).unwrap()).unwrap();
        let mut drew = false;
        for _ in 0..240 {
            pce.run_frame([0; PLAYERS]);
            drew |= pce.frame().iter().any(|&p| p != pce.frame()[0]);
        }
        // Three need hardware that is not there and clear the screen to one colour, or wait for it.
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(drew || name.contains("okitest") || name.contains("ted2") || name.contains("fastcd"), "{name}");
        seen += 1;
    }
    assert!(seen >= 20, "only {seen} programs");
}
