//! Exercise the real host with a generated Sega Saturn disc and a new process for each launch.

use std::fs;
use std::process::Command;

fn disc() -> Vec<u8> {
    let mut iso = vec![0; 32 * 2048];
    iso[..16].copy_from_slice(b"SEGA SEGASATURN ");
    iso[0x40..0x48].copy_from_slice(b"JTUBKAEL");
    iso[0xe0..0xe4].copy_from_slice(&0x1000u32.to_be_bytes());
    iso[0xe4..0xe8].copy_from_slice(&0x0600_4000u32.to_be_bytes());
    iso[0xec..0xf0].copy_from_slice(&0x0600_1e00u32.to_be_bytes());
    let program = [
        0xd105u16, 0x6210, 0x7201, 0x2120, // Increment backup RAM byte 0 once on each boot.
        0xd104, 0xe21f, 0x2121, // VDP2 back screen colour at VRAM offset 0: red.
        0xd104, 0x9208, 0x2121, // Turn the display on.
        0xaffe, 0x0009, // BRA to itself, NOP.
        0x0018, 0x0001, 0x05e0, 0x0000, 0x05f8, 0x0000, 0x8000,
    ];
    for (word, dest) in program.iter().zip(iso[0xe00..].chunks_exact_mut(2)) {
        dest.copy_from_slice(&word.to_be_bytes());
    }
    iso
}

#[test]
fn saturn_disc_keeps_backup_ram_and_resumes_from_qr_and_a_slot() {
    let root = std::env::temp_dir().join(format!("solhost-saturn-{}", std::process::id()));
    let saves = root.join("saves/saturn/Red");
    fs::create_dir_all(&saves).unwrap();
    let game = root.join("Red.iso");
    fs::write(&game, disc()).unwrap();
    fs::write(saves.join("sram"), vec![0x11; 32768]).unwrap();
    let launch = |start: &str, save: bool| {
        let mut host = Command::new(env!("CARGO_BIN_EXE_solhost"));
        host.arg("saturn").arg(&game)
            .env("SOL_DISPLAY", "offscreen").env("SOLUI_DEVICE", "tsp").env("SOL_PLAYING", root.join("playing"))
            .env("SOLHOST_DATA", &root).env("SOLHOST_SAVES", root.join("saves")).env("SOLHOST_START", start)
            .env("SOLHOST_SOUND", "0").env("SOLHOST_FRAMES", "4").env("SOLHOST_QR", "1").env("SOLHOST_STATES", "1");
        if save {
            host.env("SOLHOST_QUICK_SAVE_AT", "2");
        }
        let output = host.output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let ram = fs::read(saves.join("sram")).unwrap();
        assert_eq!(ram.len(), 32768);
        assert!(fs::read(saves.join("qr.ppm")).unwrap().ends_with(&[255, 0, 0]));
        ram[0]
    };
    assert_eq!(launch("fresh", true), 0x12);
    assert!(saves.join("qr").is_file() && saves.join("state-1").is_file());
    assert_eq!(launch("resume", false), 0x12, "Quick Resume continues past boot");
    assert_eq!(launch("fresh", false), 0x13, "a fresh boot keeps the game's backup RAM");
    assert_eq!(launch("state-1", false), 0x12, "a manual slot restores its own backup RAM");
    fs::remove_dir_all(root).unwrap();
}
